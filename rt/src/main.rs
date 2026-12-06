use rt::client::{self, AttachEnd};
use rt::paths::Paths;
use rt::{daemon, proto, pty, term};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::exit;

const HELP: &str = "rt — thin terminal session daemon (remote-term)

Usage:
  rt shell              For the terminal profile: new window = new rt session
                        (falls back to a plain shell if rt is disabled or fails)
  rt new [-n NAME]      Start a new session in this terminal
  rt attach [ID|NAME]   Attach to a session (default: most recent detached one)
  rt ls                 List sessions
  rt kill ID|NAME       End a session
  rt screen ID|NAME     Print the session's visible screen as plain text
  rt send ID|NAME TEXT  Type TEXT into the session (escapes: \\r Enter, \\e Esc, \\t, \\n, \\xNN, \\\\)
  rt status             Show what is on
  rt enable | disable   Local toggle: new windows run inside rt, or plain shells
  rt install            Copy this binary to ~/.rt/bin/rt
  rt daemon [--foreground]   (internal) run the session daemon

Environment: RT_DIR overrides ~/.rt. Inside a session, RT_SESSION holds its id.
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let paths = Paths::from_env();
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    let rest = &args[args.len().min(1)..];
    let code = match cmd {
        "shell" => cmd_shell(&paths),
        "new" => cmd_new(&paths, rest),
        "attach" | "a" => cmd_attach(&paths, rest),
        "ls" | "list" => cmd_ls(&paths),
        "kill" => cmd_kill(&paths, rest),
        "screen" => cmd_screen(&paths, rest),
        "send" => cmd_send(&paths, rest),
        "status" => cmd_status(&paths),
        "enable" => cmd_enable(&paths, true),
        "disable" => cmd_enable(&paths, false),
        "install" => cmd_install(&paths),
        "daemon" => match daemon::run(&paths, rest.iter().any(|a| a == "--foreground")) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("rt daemon: {e}");
                1
            }
        },
        "-V" | "--version" | "version" => {
            println!("rt {} (protocol {})", env!("CARGO_PKG_VERSION"), proto::VERSION);
            0
        }
        "help" | "-h" | "--help" => {
            print!("{HELP}");
            0
        }
        other => {
            eprintln!("rt: unknown command '{other}'\n\n{HELP}");
            2
        }
    };
    exit(code);
}

fn exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("rt"))
}

fn inside_session() -> Option<String> {
    std::env::var("RT_SESSION").ok().filter(|s| !s.is_empty())
}

fn finish(end: io::Result<AttachEnd>) -> i32 {
    match end {
        Ok(AttachEnd::Exited(code)) => code,
        Ok(AttachEnd::Lost) => 0,
        Err(e) => {
            eprintln!("rt: {e}");
            1
        }
    }
}

/// What the terminal profile runs. Must always end with a usable shell.
fn cmd_shell(paths: &Paths) -> i32 {
    if inside_session().is_some() || !paths.is_enabled() || !term::isatty(0) {
        pty::exec_login_shell();
    }
    let req = client::attach_request(true, "", "");
    let sock = match client::connect_or_start(paths, &exe()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("rt: {e} — starting a plain shell");
            pty::exec_login_shell();
        }
    };
    match client::attach(sock, &req) {
        Ok(AttachEnd::Exited(code)) => code,
        Ok(AttachEnd::Lost) => {
            eprintln!("\r\nrt: lost the connection to the daemon\r");
            1
        }
        Err(e) => {
            eprintln!("rt: {e} — starting a plain shell");
            pty::exec_login_shell();
        }
    }
}

fn refuse_nested() -> bool {
    if let Some(id) = inside_session() {
        eprintln!("rt: already inside rt session {id} (nesting is not supported)");
        return true;
    }
    if !term::isatty(0) {
        eprintln!("rt: needs a terminal");
        return true;
    }
    false
}

fn cmd_new(paths: &Paths, args: &[String]) -> i32 {
    if refuse_nested() {
        return 1;
    }
    let name = match args {
        [] => "",
        [flag, name] if flag == "-n" => name.as_str(),
        _ => {
            eprintln!("usage: rt new [-n NAME]");
            return 2;
        }
    };
    let req = client::attach_request(true, "", name);
    finish(client::connect_or_start(paths, &exe()).and_then(|s| client::attach(s, &req)))
}

fn cmd_attach(paths: &Paths, args: &[String]) -> i32 {
    if refuse_nested() {
        return 1;
    }
    let target = args.first().map(String::as_str).unwrap_or("");
    let req = client::attach_request(false, target, "");
    match client::connect(paths) {
        Ok(sock) => finish(client::attach(sock, &req)),
        Err(_) => {
            eprintln!("rt: no sessions (the daemon is not running)");
            1
        }
    }
}

fn human_age(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86400 => format!("{}h{:02}m", s / 3600, (s % 3600) / 60),
        s => format!("{}d", s / 86400),
    }
}

fn cmd_ls(paths: &Paths) -> i32 {
    let reply = match client::request(paths, proto::LIST, "") {
        Ok(r) => r,
        Err(_) => {
            println!("no sessions (the daemon is not running)");
            return 0;
        }
    };
    let rows: Vec<Vec<&str>> = reply
        .lines()
        .filter_map(|l| l.strip_prefix("session\t"))
        .map(|l| l.split('\t').collect())
        .filter(|f: &Vec<&str>| f.len() >= 7)
        .collect();
    if rows.is_empty() {
        println!("no sessions");
        return 0;
    }
    let home = std::env::var("HOME").unwrap_or_default();
    println!("{:<4} {:<12} {:<9} {:<8} {:<10} {:<6} CWD", "ID", "NAME", "WINDOWS", "SIZE", "RUNNING", "AGE");
    for f in rows {
        let cwd = if !home.is_empty() && f[5].starts_with(&home) { format!("~{}", &f[5][home.len()..]) } else { f[5].to_string() };
        let windows = if f[2] == "0" { "detached".to_string() } else { f[2].to_string() };
        let age = human_age(f[6].parse().unwrap_or(0));
        println!("{:<4} {:<12} {:<9} {:<8} {:<10} {:<6} {}", f[0], f[1], windows, f[3], f[4], age, cwd);
    }
    0
}

fn cmd_kill(paths: &Paths, args: &[String]) -> i32 {
    let Some(target) = args.first() else {
        eprintln!("usage: rt kill ID|NAME");
        return 2;
    };
    match client::request(paths, proto::KILL, target) {
        Ok(msg) => {
            print!("{msg}");
            0
        }
        Err(e) => {
            eprintln!("rt: {e}");
            1
        }
    }
}

fn cmd_screen(paths: &Paths, args: &[String]) -> i32 {
    let Some(target) = args.first() else {
        eprintln!("usage: rt screen ID|NAME");
        return 2;
    };
    match client::request(paths, proto::SCREEN, target) {
        Ok(text) => {
            println!("{}", text.trim_end());
            0
        }
        Err(e) => {
            eprintln!("rt: {e}");
            1
        }
    }
}

/// Interpret \r \n \t \e \xNN \\ in a command-line argument.
fn unescape(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            i += 1;
            match b[i] {
                b'r' => out.push(b'\r'),
                b'n' => out.push(b'\n'),
                b't' => out.push(b'\t'),
                b'e' => out.push(0x1b),
                b'\\' => out.push(b'\\'),
                b'x' => {
                    let hex = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
                    match hex {
                        Some(v) => {
                            out.push(v);
                            i += 2;
                        }
                        None => out.extend_from_slice(b"\\x"),
                    }
                }
                other => {
                    out.push(b'\\');
                    out.push(other);
                }
            }
        } else {
            out.push(b[i]);
        }
        i += 1;
    }
    out
}

fn cmd_send(paths: &Paths, args: &[String]) -> i32 {
    let [target, text @ ..] = args else {
        eprintln!("usage: rt send ID|NAME TEXT");
        return 2;
    };
    if text.is_empty() {
        eprintln!("usage: rt send ID|NAME TEXT");
        return 2;
    }
    let data = unescape(&text.join(" "));
    match client::request_raw(paths, proto::SEND, &proto::send_request(target, &data)) {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("rt: {e}");
            1
        }
    }
}

fn cmd_status(paths: &Paths) -> i32 {
    println!("local integration : {}", if paths.is_enabled() { "enabled (new windows run inside rt)" } else { "disabled (new windows get a plain shell)" });
    match client::request(paths, proto::LIST, "") {
        Ok(reply) => {
            let mut lines = reply.lines();
            let daemon: Vec<&str> = lines.next().unwrap_or("").split('\t').collect();
            let sessions: Vec<Vec<&str>> = lines.filter_map(|l| l.strip_prefix("session\t")).map(|l| l.split('\t').collect()).collect();
            let detached = sessions.iter().filter(|f| f.get(2) == Some(&"0")).count();
            println!(
                "daemon            : running (pid {}, up {})",
                daemon.get(1).unwrap_or(&"?"),
                human_age(daemon.get(2).and_then(|s| s.parse().ok()).unwrap_or(0))
            );
            println!("sessions          : {} ({} detached)", sessions.len(), detached);
        }
        Err(_) => println!("daemon            : not running (starts with the first rt window)"),
    }
    println!("remote access     : off (not available before M2)");
    if let Some(id) = inside_session() {
        println!("this terminal     : rt session {id}");
    }
    println!("data directory    : {}", paths.dir.display());
    0
}

fn cmd_enable(paths: &Paths, on: bool) -> i32 {
    let result = if on {
        paths.ensure().and_then(|_| fs::write(paths.enabled_flag(), b"1\n"))
    } else {
        match fs::remove_file(paths.enabled_flag()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            r => r,
        }
    };
    if let Err(e) = result {
        eprintln!("rt: {e}");
        return 1;
    }
    if on {
        let bin = if paths.installed_bin().exists() { paths.installed_bin() } else { exe() };
        println!("rt enabled: new terminal windows will run inside rt,");
        println!("as long as your terminal profile starts them with:\n\n    {} shell\n", bin.display());
        println!("Terminal.app: Settings > Profiles > (your profile) > Shell > Startup > Run command,");
        println!("              and untick \"Run inside shell\".");
        println!("iTerm2:       Settings > Profiles > General > Command > Command.");
        println!("\nTurn it off any time with `rt disable` (existing sessions keep running).");
    } else {
        println!("rt disabled: new terminal windows get a plain shell. Existing sessions keep running.");
    }
    0
}

fn cmd_install(paths: &Paths) -> i32 {
    let dest = paths.installed_bin();
    let result = (|| -> io::Result<()> {
        paths.ensure()?;
        fs::create_dir_all(dest.parent().unwrap())?;
        // Copy then rename, so a running daemon keeps its (old) binary intact.
        let tmp = dest.with_extension("new");
        fs::copy(exe(), &tmp)?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
        fs::rename(&tmp, &dest)
    })();
    match result {
        Ok(()) => {
            println!("installed {}", dest.display());
            println!("next: `{} enable`, then set your terminal profile command (shown by enable).", dest.display());
            0
        }
        Err(e) => {
            eprintln!("rt: install failed: {e}");
            1
        }
    }
}
