use rt::client::{self, AttachEnd};
use rt::paths::Paths;
use rt::{claude, daemon, proto, pty, remote, term};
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

Claude Code (session states on the phone: working / needs you / done):
  rt claude install     Add rt's hooks to ~/.claude/settings.json (backup kept)
  rt claude uninstall   Remove them (nothing else in the file changes)
  rt claude status      Show whether they are installed
  rt hook               (called by Claude Code's hooks; does nothing outside rt)

Remote access (phone/browser on the same Wi-Fi; off by default):
  rt remote on [--for 2h | --no-limit] [--port N]
                        Open http://<mac>.local:7681 and show a pairing QR code; when it's
                        already on, only changes the time limit (devices stay connected)
  rt remote off         Close the port and disconnect every device (sessions keep running)
  rt remote pair        New one-time pairing code + QR code (valid 10 min, one device)
  rt remote devices     List paired devices
  rt remote forget N|all   Unpair a device (it is disconnected right away)
  rt remote             Remote access status

  rt install            Copy this binary to ~/.rt/bin/rt
  rt daemon [--foreground]   (internal) run the session daemon

Environment: RT_DIR overrides ~/.rt. Inside a session, RT_SESSION holds its id.
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let paths = Paths::from_env();
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    let rest = &args[args.len().min(1)..];
    if quiet_on_broken_pipe(cmd, rest) {
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    }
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
        "remote" => cmd_remote(&paths, rest),
        "hook" => claude::run_hook(&paths),
        "claude" => cmd_claude(&paths, rest),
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

/// Commands that just print end quietly when their reader goes away (`rt ls | head`), like other
/// Unix tools; Rust ignores SIGPIPE by default, which turns that into a panic. The long-running
/// parts (daemon, remote server, terminal client, Claude hook) keep ignoring it: a client that
/// disconnects must never kill them.
fn quiet_on_broken_pipe(cmd: &str, rest: &[String]) -> bool {
    match cmd {
        "daemon" | "shell" | "new" | "attach" | "a" | "hook" => false,
        "remote" => rest.first().map(String::as_str) != Some("serve"),
        _ => true,
    }
}

fn exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("rt"))
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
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
    println!("{:<4} {:<12} {:<9} {:<7} {:<8} {:<10} {:<6} {:<14} CWD", "ID", "NAME", "WINDOWS", "REMOTE", "SIZE", "RUNNING", "AGE", "CLAUDE");
    for f in rows {
        let cwd = if !home.is_empty() && f[5].starts_with(&home) { format!("~{}", &f[5][home.len()..]) } else { f[5].to_string() };
        let windows = if f[2] == "0" { "detached".to_string() } else { f[2].to_string() };
        let remote = match f.get(7) {
            Some(n) if *n != "0" => n.to_string(),
            _ => "-".to_string(),
        };
        let age = human_age(f[6].parse().unwrap_or(0));
        let now = unix_now();
        let claude = match f.get(8).and_then(|j| rt::json::parse(j).ok()) {
            None => "-".to_string(),
            Some(c) => {
                let since = c.get("since").and_then(|v| if let rt::json::Value::Num(n) = v { n.parse::<u64>().ok() } else { None }).unwrap_or(now);
                let since = human_age(now.saturating_sub(since));
                match c.str_of("state") {
                    "needs" => format!("NEEDS YOU {since}"),
                    "working" => format!("working {since}"),
                    "done" => format!("done {since}"),
                    "error" => format!("ERROR {since}"),
                    other => other.to_string(),
                }
            }
        };
        println!("{:<4} {:<12} {:<9} {:<7} {:<8} {:<10} {:<6} {:<14} {}", f[0], f[1], windows, remote, f[3], f[4], age, claude, cwd);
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
    println!("remote access     : {}", remote_summary(paths));
    let rule = claude::uploads_rule(&paths.uploads(), &std::env::var("HOME").unwrap_or_default());
    let hooks = match claude::status(&claude::settings_path(), &rule) {
        Ok((evs, true)) if evs.len() == claude::EVENTS.len() => "installed (session states on the phone)".to_string(),
        Ok((evs, _)) if evs.is_empty() => "not installed (`rt claude install`)".to_string(),
        Ok((evs, has_rule)) => format!(
            "partly installed ({}/{} events{}; run `rt claude install`)",
            evs.len(),
            claude::EVENTS.len(),
            if has_rule { "" } else { ", photo rule missing" }
        ),
        Err(e) => format!("unknown ({e})"),
    };
    println!("claude hooks      : {hooks}");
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

// ---------------------------------------------------------------------------------------------
// Remote access

fn remote_summary(paths: &Paths) -> String {
    match remote::status(paths) {
        None => "off".to_string(),
        Some(st) => {
            let urls = remote::urls(st.port);
            let mut extra = vec![format!("{} connected", st.connected)];
            if let Some(t) = st.until {
                extra.push(format!("until {}", remote::until_text(t, unix_now())));
            }
            format!("ON  {}  ({})", urls.main, extra.join(", "))
        }
    }
}

fn cmd_remote(paths: &Paths, args: &[String]) -> i32 {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    let rest = &args[args.len().min(1)..];
    match sub {
        "on" => remote_on(paths, rest),
        "off" => match remote::stop(paths) {
            Ok(Some(n)) => {
                let devices = if n > 0 { format!(", {n} device{} disconnected", if n > 1 { "s" } else { "" }) } else { String::new() };
                println!("Remote access is OFF: port closed{devices}. Sessions keep running.");
                0
            }
            Ok(None) => {
                println!("Remote access is already off.");
                0
            }
            Err(e) => {
                eprintln!("rt: {e}");
                1
            }
        },
        "pair" => match remote::status(paths) {
            None => {
                eprintln!("Remote access is off. `rt remote on` turns it on and shows a pairing code.");
                1
            }
            Some(st) => match remote::new_pairing(paths) {
                Ok(code) => {
                    print_pairing(&remote::urls(st.port).main, &code);
                    0
                }
                Err(e) => {
                    eprintln!("rt: {e}");
                    1
                }
            },
        },
        "devices" => {
            let devices = remote::load_devices(paths);
            if devices.is_empty() {
                println!("No paired devices. `rt remote on` shows a pairing code.");
            }
            for (i, d) in devices.iter().enumerate() {
                println!("{:>2}. {:<28} paired {}", i + 1, d.name, remote::local_time(d.created, "%Y-%m-%d %H:%M"));
            }
            0
        }
        "forget" => {
            let Some(which) = rest.first() else {
                eprintln!("usage: rt remote forget N|all   (numbers from `rt remote devices`)");
                return 2;
            };
            match remote::forget(paths, which) {
                Ok(names) if names.is_empty() => {
                    println!("No paired devices.");
                    0
                }
                Ok(names) => {
                    println!("Forgot: {} (disconnected if online).", names.join(", "));
                    0
                }
                Err(e) => {
                    eprintln!("rt: {e}");
                    1
                }
            }
        }
        "status" => {
            println!("remote access: {}", remote_summary(paths));
            let n = remote::load_devices(paths).len();
            println!("paired devices: {n}{}", if n > 0 { " (`rt remote devices`)" } else { "" });
            0
        }
        "serve" => {
            let port = match parse_port(rest) {
                Ok(p) => p,
                Err(code) => return code,
            };
            match remote::serve(paths, &exe(), port) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("rt remote: {e}");
                    1
                }
            }
        }
        other => {
            eprintln!("rt: unknown remote command '{other}' (on, off, pair, devices, forget, status)");
            2
        }
    }
}

fn parse_port(args: &[String]) -> Result<u16, i32> {
    match args.iter().position(|a| a == "--port") {
        None => Ok(remote::DEFAULT_PORT),
        Some(i) => args.get(i + 1).and_then(|p| p.parse().ok()).ok_or_else(|| {
            eprintln!("rt: --port needs a number");
            2
        }),
    }
}

fn remote_on(paths: &Paths, args: &[String]) -> i32 {
    let port = match parse_port(args) {
        Ok(p) => p,
        Err(code) => return code,
    };
    let no_limit = args.iter().any(|a| a == "--no-limit");
    let limit = match args.iter().position(|a| a == "--for") {
        Some(_) if no_limit => {
            eprintln!("rt: use either --for or --no-limit");
            return 2;
        }
        None if no_limit => remote::TimeLimit::Never,
        None => remote::TimeLimit::Keep,
        Some(i) => match args.get(i + 1).and_then(|d| remote::parse_duration(d)) {
            Some(secs) => remote::TimeLimit::At(unix_now() + secs),
            None => {
                eprintln!("rt: --for needs a duration like 30m, 2h or 1h30m");
                return 2;
            }
        },
    };
    let already = match remote::start(paths, &exe(), port, limit) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("rt: could not turn remote access on: {e}");
            return 1;
        }
    };
    let Some(st) = remote::status(paths) else {
        eprintln!("rt: the remote server stopped right away (see {})", paths.remote_log().display());
        return 1;
    };
    let urls = remote::urls(st.port);
    let limit = match st.until {
        Some(t) => format!(" until {}", remote::until_text(t, unix_now())),
        None => " (no time limit; add --for 2h to turn it off automatically)".to_string(),
    };
    println!("Remote access is {}{limit}", if already { "already ON" } else { "ON" });
    println!();
    println!("  On your iPhone, same Wi-Fi:  {}", urls.main);
    if let Some(ip) = &urls.ip {
        println!("  (or by address:             {ip})");
    }
    if !urls.on_lan {
        println!("  Warning: no Wi-Fi/Ethernet network found; only this Mac can connect for now.");
    }
    let code = match remote::new_pairing(paths) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("rt: could not create a pairing code: {e}");
            return 1;
        }
    };
    let devices = remote::load_devices(paths).len();
    println!("  Paired devices: {devices}    Turn off: rt remote off");
    println!("  Plain HTTP, not encrypted: use it on your home Wi-Fi only.");
    print_pairing(&urls.main, &code);
    0
}

/// Pairing instructions, with the QR code printed last so it stays fully on screen.
fn print_pairing(url: &str, code: &str) {
    println!();
    println!(
        "  New device? Scan this with the Camera app, or type {} on the page (one device, {} min):",
        remote::format_code(code),
        remote::PAIR_TTL_SECS / 60
    );
    if let Some((qr, height)) = remote::qr_text(&remote::pairing_link(url, code)) {
        if let Some((rows, _)) = term::window_size(1)
            && (rows as usize) < height + 2
        {
            println!("  (make this window at least {} lines tall to see the whole code)", height + 2);
        }
        print!("{qr}");
    }
}

// ---------------------------------------------------------------------------------------------
// Claude Code hooks

fn cmd_claude(paths: &Paths, args: &[String]) -> i32 {
    let settings = claude::settings_path();
    let rule = claude::uploads_rule(&paths.uploads(), &std::env::var("HOME").unwrap_or_default());
    match args.first().map(String::as_str).unwrap_or("status") {
        "install" => {
            let command = claude::hook_command(paths, &exe());
            match claude::install(&settings, &command, &rule) {
                Ok((added, rule_added)) => {
                    if added.is_empty() {
                        println!("rt's hooks are already in {}.", settings.display());
                    } else {
                        let n = added.len();
                        println!("Added rt's hook to {n} event{} in {}:", if n == 1 { "" } else { "s" }, settings.display());
                        println!("  {}", added.join(", "));
                        println!("  command: {command}  (timeout 5 s; does nothing outside rt sessions)");
                    }
                    if rule_added {
                        println!("Allowed Claude to read the photos you send from the phone: {rule}");
                    }
                    if !added.is_empty() || rule_added {
                        println!("Your file from before rt is kept as {}.", settings.with_file_name("settings.json.rt-backup").display());
                        println!("Claude sessions started from now on use it; running ones may need a restart.");
                    }
                    0
                }
                Err(e) => {
                    eprintln!("rt: {e}");
                    1
                }
            }
        }
        "uninstall" => match claude::uninstall(&settings, &rule) {
            Ok((0, false)) => {
                println!("rt's hooks are not in {}.", settings.display());
                0
            }
            Ok((n, rule_removed)) => {
                println!("Removed {n} rt hook entries{} from {} (nothing else changed).", if rule_removed { " and the photo rule" } else { "" }, settings.display());
                0
            }
            Err(e) => {
                eprintln!("rt: {e}");
                1
            }
        },
        "status" => match claude::status(&settings, &rule) {
            Ok((evs, has_rule)) => {
                println!("{}: rt hooks on {}/{} events", settings.display(), evs.len(), claude::EVENTS.len());
                println!("photos from the phone: {}", if has_rule { format!("Claude may read them ({rule})") } else { "not allowed yet (rt claude install adds it)".into() });
                0
            }
            Err(e) => {
                eprintln!("rt: {e}");
                1
            }
        },
        other => {
            eprintln!("rt: unknown claude command '{other}' (install, uninstall, status)");
            2
        }
    }
}
