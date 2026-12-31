//! End-to-end tests of remote access: `rt remote on/off`, the page, pairing, and a phone-like
//! WebSocket client attached to real sessions.
mod common;

use common::*;
use rt::client;
use rt::proto;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Instant;

/// Turns remote access off when the test ends, even on failure.
struct Remote<'a> {
    env: &'a TestEnv,
    port: u16,
}

impl<'a> Remote<'a> {
    fn on(env: &'a TestEnv, extra: &[&str]) -> Remote<'a> {
        let mut args = vec!["remote", "on", "--port", "0"];
        args.extend_from_slice(extra);
        let out = env.rt(&args);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "rt remote on failed: {stdout}{}", String::from_utf8_lossy(&out.stderr));
        assert!(stdout.contains("Remote access is ON"), "{stdout}");
        assert!(stdout.contains("on the page (one device, 10 min)"), "{stdout}");
        assert!(stdout.contains("\x1b[40m") && !stdout.contains('█'), "QR code drawn with background colours");
        let state = fs::read_to_string(env.paths.remote_state()).expect("state file");
        let port = state.lines().find_map(|l| l.strip_prefix("port=")).unwrap().parse().unwrap();
        Remote { env, port }
    }

    fn host(&self) -> String {
        format!("localhost:{}", self.port)
    }

    fn pairing_code(&self) -> String {
        let text = fs::read_to_string(self.env.paths.remote_pair()).expect("pairing code");
        text.split('\t').next().unwrap().to_string()
    }

    fn ws(&self) -> Ws {
        Ws::connect(self.port, &self.host(), Some(&format!("http://{}", self.host()))).expect("websocket")
    }

    /// Pair a new device; returns the connection (ready) and its token.
    fn pair(&self, name: &str) -> (Ws, String) {
        let mut ws = self.ws();
        ws.text(&format!("pair {} {name}", self.pairing_code()));
        let paired = ws.expect("paired");
        let token = field(&paired, "token");
        let ready = ws.expect("ready");
        // The Mac's addresses, for the app to try another one when one doesn't answer.
        assert!(ready.contains(r#""addrs":["#), "{ready}");
        for addr in ready.split(r#""addrs":["#).nth(1).unwrap().split(']').next().unwrap().split(',').filter(|a| !a.is_empty()) {
            assert!(addr.ends_with(&format!(":{}\"", self.port)) && !addr.contains("169.254."), "{addr} in {ready}");
        }
        (ws, token)
    }
}

impl Drop for Remote<'_> {
    fn drop(&mut self) {
        let _ = self.env.rt(&["remote", "off"]);
    }
}

/// A string field from a flat JSON message.
fn field(json: &str, name: &str) -> String {
    let key = format!("\"{name}\":\"");
    let start = json.find(&key).unwrap_or_else(|| panic!("no {name} in {json}")) + key.len();
    json[start..].split('"').next().unwrap().to_string()
}

fn http_get(port: u16, host: &str, path: &str) -> (String, String, Vec<u8>) {
    http_get_with(port, host, path, "")
}

/// `headers`: extra header lines, each ending with \r\n.
fn http_get_with(port: u16, host: &str, path: &str, headers: &str) -> (String, String, Vec<u8>) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(TIMEOUT)).unwrap();
    write!(s, "GET {path} HTTP/1.1\r\nHost: {host}\r\n{headers}\r\n").unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("response head");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let status = head.lines().next().unwrap_or("").to_string();
    (status, head, raw[split + 4..].to_vec())
}

/// Minimal WebSocket client, masking its frames like a browser.
struct Ws {
    w: TcpStream,
    r: BufReader<TcpStream>,
    output: String,
}

enum Frame {
    Text(String),
    Binary(Vec<u8>),
    Closed,
}

impl Ws {
    fn connect(port: u16, host: &str, origin: Option<&str>) -> Result<Ws, String> {
        let w = TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
        w.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut req = format!(
            "GET /ws HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n"
        );
        if let Some(o) = origin {
            req.push_str(&format!("Origin: {o}\r\n"));
        }
        req.push_str("\r\n");
        (&w).write_all(req.as_bytes()).unwrap();
        let mut r = BufReader::new(w.try_clone().unwrap());
        let mut status = String::new();
        r.read_line(&mut status).map_err(|e| e.to_string())?;
        loop {
            let mut line = String::new();
            if r.read_line(&mut line).map_err(|e| e.to_string())? == 0 || line == "\r\n" {
                break;
            }
            if line.starts_with("Sec-WebSocket-Accept") {
                assert!(line.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="), "bad accept key: {line}");
            }
        }
        if !status.contains(" 101 ") {
            return Err(status.trim().to_string());
        }
        Ok(Ws { w, r, output: String::new() })
    }

    fn frame(&mut self, op: u8, payload: &[u8]) {
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        let mut f = vec![0x80 | op];
        match payload.len() {
            n if n < 126 => f.push(0x80 | n as u8),
            n if n <= 0xFFFF => {
                f.push(0x80 | 126);
                f.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                f.push(0x80 | 127);
                f.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        f.extend_from_slice(&mask);
        f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        let _ = self.w.write_all(&f);
    }

    fn text(&mut self, t: &str) {
        self.frame(0x1, t.as_bytes());
    }

    fn input(&mut self, t: &str) {
        self.frame(0x2, t.as_bytes());
    }

    fn recv(&mut self) -> Frame {
        let mut hdr = [0u8; 2];
        if self.r.read_exact(&mut hdr).is_err() {
            return Frame::Closed;
        }
        let len = match hdr[1] & 0x7F {
            126 => {
                let mut b = [0u8; 2];
                self.r.read_exact(&mut b).unwrap();
                u16::from_be_bytes(b) as usize
            }
            127 => {
                let mut b = [0u8; 8];
                self.r.read_exact(&mut b).unwrap();
                u64::from_be_bytes(b) as usize
            }
            n => n as usize,
        };
        let mut payload = vec![0u8; len];
        if self.r.read_exact(&mut payload).is_err() {
            return Frame::Closed;
        }
        match hdr[0] & 0x0F {
            0x1 => Frame::Text(String::from_utf8(payload).unwrap()),
            0x2 => Frame::Binary(payload),
            0x8 => Frame::Closed,
            _ => self.recv(), // ping/pong
        }
    }

    /// Next JSON message of type `t` (terminal output seen meanwhile is kept).
    fn expect(&mut self, t: &str) -> String {
        let want = format!("\"t\":\"{t}\"");
        let end = Instant::now() + TIMEOUT;
        loop {
            assert!(Instant::now() < end, "timeout waiting for {t}");
            match self.recv() {
                Frame::Text(j) if j.contains(&want) => return j,
                Frame::Text(j) => assert!(!j.contains("\"t\":\"error\""), "error while waiting for {t}: {j}"),
                Frame::Binary(b) => self.output.push_str(&String::from_utf8_lossy(&b)),
                Frame::Closed => panic!("connection closed while waiting for {t}"),
            }
        }
    }

    /// Send a command that must fail; returns the error message.
    fn expect_error(&mut self, command: &str) -> String {
        self.text(command);
        self.expect("error")
    }

    /// Wait until the terminal output contains `needle`; JSON messages are returned.
    fn wait_output(&mut self, needle: &str) -> Vec<String> {
        let mut json = Vec::new();
        let end = Instant::now() + TIMEOUT;
        while !self.output.contains(needle) {
            assert!(Instant::now() < end, "timeout waiting for output {needle:?}; got {:?}", self.output);
            match self.recv() {
                Frame::Text(j) => json.push(j),
                Frame::Binary(b) => self.output.push_str(&String::from_utf8_lossy(&b)),
                Frame::Closed => panic!("closed while waiting for {needle:?}; got {:?}", self.output),
            }
        }
        let i = self.output.find(needle).unwrap() + needle.len();
        self.output.drain(..i);
        json
    }

    fn wait_closed(&mut self) {
        let end = Instant::now() + TIMEOUT;
        loop {
            assert!(Instant::now() < end, "connection still open");
            if let Frame::Closed = self.recv() {
                return;
            }
        }
    }
}

fn session_line(env: &TestEnv, id: &str) -> Vec<String> {
    env.sessions()
        .into_iter()
        .find(|l| l.split('\t').nth(1) == Some(id))
        .map(|l| l.split('\t').map(String::from).collect())
        .unwrap_or_default()
}

#[test]
fn remote_access_toggles_the_port_and_serves_the_page() {
    let env = TestEnv::new("remote-toggle");
    let st = env.rt(&["remote"]);
    assert!(String::from_utf8_lossy(&st.stdout).contains("remote access: off"));

    let remote = Remote::on(&env, &[]);
    let port = remote.port;

    let (status, head, body) = http_get(port, &remote.host(), "/");
    assert!(status.contains("200"), "{status}");
    assert!(String::from_utf8_lossy(&body).contains("<title>rt</title>"));
    assert!(head.contains("Content-Security-Policy: default-src 'self'"), "{head}");
    let (status, head, body) = http_get(port, &remote.host(), "/xterm.js");
    assert!(status.contains("200") && body.len() > 100_000);
    assert!(!String::from_utf8_lossy(&body).contains("?."), "xterm.js must be the Safari 12 build");
    // Revalidation: the same file again costs a 304 with no body; another tag gets the file.
    let tag = head.lines().find_map(|l| l.strip_prefix("ETag: ")).expect("ETag").to_string();
    assert!(head.contains("Cache-Control: no-cache"), "{head}");
    let (status, head, body) = http_get_with(port, &remote.host(), "/xterm.js", &format!("If-None-Match: {tag}\r\n"));
    assert!(status.contains(" 304 ") && body.is_empty() && head.contains(&format!("ETag: {tag}")), "{head}");
    let (status, _, body) = http_get_with(port, &remote.host(), "/xterm.js", "If-None-Match: \"0000000000000000\"\r\n");
    assert!(status.contains(" 200 ") && body.len() > 100_000, "{status}");
    let (_, app_head, _) = http_get(port, &remote.host(), "/app.js");
    assert!(!app_head.contains(&format!("ETag: {tag}")), "each file has its own tag");
    assert!(http_get(port, &remote.host(), "/compat.js").0.contains("200"));
    assert!(http_get(port, &remote.host(), "/nope").0.contains("404"));
    // The QR code's upper-case link redirects to the page with the code in the #fragment.
    let (status, head, _) = http_get(port, &remote.host(), "/P/ABCD2345");
    assert!(status.contains("302") && head.contains("Location: /#pair=ABCD2345"), "{head}");
    // DNS rebinding: a foreign host name pointing at this Mac is refused.
    assert!(http_get(port, &format!("evil.example:{port}"), "/").0.contains("421"));

    let status = String::from_utf8_lossy(&env.rt(&["status"]).stdout).into_owned();
    assert!(status.contains("remote access     : ON"), "{status}");

    let out = env.rt(&["remote", "off"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("Remote access is OFF: port closed"));
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "port must be closed when off");
    assert!(!env.paths.remote_state().exists());
    let again = env.rt(&["remote", "off"]);
    assert!(String::from_utf8_lossy(&again.stdout).contains("already off"));
}

#[test]
fn a_phone_pairs_attaches_types_and_follows_the_size_policy() {
    let env = TestEnv::new("remote-phone");
    // A terminal window on the Mac (80x24) running a session.
    let mut mac = Conn::attach(&env, env.req(true, "", 24, 80));
    mac.send("echo mark-$((40+2))\n");
    mac.wait_for("mark-42");

    let remote = Remote::on(&env, &[]);

    // Other websites can't open the socket (wrong or missing Origin).
    let err = Ws::connect(remote.port, &remote.host(), Some("http://evil.example")).err().unwrap();
    assert!(err.contains("403"), "{err}");
    assert!(Ws::connect(remote.port, &remote.host(), None).err().unwrap().contains("403"));

    // Nothing works before pairing.
    let mut ws = remote.ws();
    ws.text("list");
    ws.expect("denied");
    ws.text("auth 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef");
    ws.expect("denied");
    ws.text("pair ZZZZ-ZZZZ Test phone");
    assert!(ws.expect("denied").contains("Wrong pairing code"));
    // The right code (typed with a dash, lower case) pairs the device.
    let code = remote.pairing_code();
    ws.text(&format!("pair {}-{} Test phone", code[..4].to_lowercase(), &code[4..]));
    let token = field(&ws.expect("paired"), "token");
    assert_eq!(token.len(), 64);
    ws.expect("ready");
    assert!(!env.paths.remote_pair().exists(), "a pairing code works once");
    assert!(fs::read_to_string(env.paths.remote_devices()).unwrap().contains("Test phone"));
    let devices = String::from_utf8_lossy(&env.rt(&["remote", "devices"]).stdout).into_owned();
    assert!(devices.contains("1. Test phone"), "{devices}");

    ws.text("list");
    let list = ws.expect("sessions");
    assert!(list.contains("\"id\":1,") && list.contains("\"windows\":1,"), "{list}");

    // Attach with a phone-sized screen: it gets the current screen, and the session takes the
    // smallest size (24 rows from the Mac, 45 columns from the phone).
    ws.text("attach 1 30 45");
    assert!(ws.expect("attached").contains("\"id\":1"));
    let size = ws.expect("size");
    assert!(size.contains("\"rows\":24,\"cols\":45"), "{size}");
    ws.wait_output("mark-42");
    mac.wait_shell_size("24 45");
    mac.send("echo seen-$((2+3))\n");
    ws.wait_output("seen-5");
    assert_eq!(session_line(&env, "1").get(8).map(String::as_str), Some("1"), "one remote client");

    // Typing on the phone reaches the shell; both screens see it.
    ws.input("echo from-$((6*7))\r");
    ws.wait_output("from-42");
    mac.wait_for("from-42");

    // Phone in the background: the Mac window gets its full size back.
    ws.text("resize 0 0");
    mac.wait_shell_size("24 80");
    // Back in the foreground.
    ws.text("resize 30 45");
    mac.wait_shell_size("24 45");

    // The same device reconnects later with its token.
    let mut again = remote.ws();
    again.text(&format!("auth {token}"));
    again.expect("ready");
    drop(again);

    // Forgetting the device on the Mac disconnects it, and its token stops working.
    let out = env.rt(&["remote", "forget", "1"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("Forgot: Test phone"));
    ws.wait_closed();
    let mut retry = remote.ws();
    retry.text(&format!("auth {token}"));
    retry.expect("denied");

    // The session itself never noticed: still running, still attached to the Mac window.
    env.wait_until("phone detached", || session_line(&env, "1").get(8).map(String::as_str) == Some("0"));
    mac.wait_shell_size("24 80");
    mac.send("exit\n");
    mac.out.wait_closed();
}

#[test]
fn a_session_started_from_the_phone_reports_its_exit() {
    let env = TestEnv::new("remote-new");
    let remote = Remote::on(&env, &[]);
    let (mut ws, _) = remote.pair("Test phone");
    ws.text("new 30 50");
    let attached = ws.expect("attached");
    assert!(attached.contains("\"id\":1"), "{attached}");
    assert!(ws.expect("size").contains("\"rows\":30,\"cols\":50"));
    ws.input("echo \"hi-$((1+1)) [$TERM${COLORTERM:+ $COLORTERM}] $(stty size)\"\r");
    ws.wait_output("hi-2 [xterm-256color] 30 50");
    ws.input("exit 5\r");
    let exit = ws.expect("exit");
    assert!(exit.contains("\"id\":1,\"code\":5"), "{exit}");
    env.wait_until("session gone", || env.sessions().is_empty());
}

#[test]
fn five_wrong_pairing_codes_cancel_the_code() {
    let env = TestEnv::new("remote-brute");
    let remote = Remote::on(&env, &[]);
    let code = remote.pairing_code();
    let mut ws = remote.ws();
    for i in 1..=5 {
        ws.text("pair 22222222 Guess");
        let reply = ws.expect("denied");
        if i == 5 {
            assert!(reply.contains("Too many wrong codes"), "{reply}");
        }
    }
    ws.text(&format!("pair {code} Late"));
    assert!(ws.expect("denied").contains("No pairing code is active"));
    // A new code from the Mac works again.
    let out = env.rt(&["remote", "pair"]);
    assert!(out.status.success());
    let (_ws, token) = remote.pair("Phone");
    assert_eq!(token.len(), 64);
}

#[test]
fn remote_on_for_turns_itself_off() {
    let env = TestEnv::new("remote-for");
    let remote = Remote::on(&env, &["--for", "2s"]);
    let port = remote.port;
    let status = String::from_utf8_lossy(&env.rt(&["remote"]).stdout).into_owned();
    assert!(status.contains("until"), "{status}");
    env.wait_until("auto-off", || !env.paths.remote_state().exists());
    env.wait_until("port closed", || TcpStream::connect(("127.0.0.1", port)).is_err());
    assert!(String::from_utf8_lossy(&env.rt(&["remote"]).stdout).contains("remote access: off"));
    assert!(client::request(&env.paths, proto::LIST, "").is_err(), "no daemon was needed");
}

/// A number field (or null) from a flat JSON message.
fn num_field(json: &str, name: &str) -> Option<u64> {
    let key = format!("\"{name}\":");
    let start = json.find(&key).unwrap_or_else(|| panic!("no {name} in {json}")) + key.len();
    json[start..].split([',', '}']).next().unwrap().parse().ok()
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

#[test]
fn the_time_limit_can_be_changed_while_on() {
    let env = TestEnv::new("remote-time");
    let remote = Remote::on(&env, &["--for", "1h"]);
    let (mut ws, _) = remote.pair("Phone");
    let until = num_field(&ws.expect("sessions"), "until").expect("the page is told the auto-off time");
    assert!(until.abs_diff(unix_now() + 3600) <= 2, "{until}");

    // From the phone: one more hour, on top of what was left.
    ws.text("time add 3600");
    assert_eq!(num_field(&ws.expect("time"), "until"), Some(until + 3600));
    assert_eq!(num_field(&ws.expect("sessions"), "until"), Some(until + 3600), "pushed to every page");
    assert!(ws.expect_error("time add 5").contains("Usage"));
    // No limit, then a limit again (counted from now).
    ws.text("time none");
    assert_eq!(num_field(&ws.expect("time"), "until"), None);
    assert!(!env.paths.remote_until().exists());
    assert!(!String::from_utf8_lossy(&env.rt(&["remote"]).stdout).contains("until"));
    ws.text("time add 3600");
    assert!(num_field(&ws.expect("time"), "until").unwrap().abs_diff(unix_now() + 3600) <= 2);
    let audit = fs::read_to_string(env.paths.audit_log()).unwrap();
    assert!(audit.contains("Phone\t-\tremote-time\tno time limit"), "{audit}");

    // From the Mac, while on: only the limit changes, the phone stays connected and is told.
    let pushed_until = |ws: &mut Ws, ok: &dyn Fn(Option<u64>) -> bool| {
        let end = Instant::now() + TIMEOUT;
        while !ok(num_field(&ws.expect("sessions"), "until")) {
            assert!(Instant::now() < end, "time limit never pushed");
        }
    };
    let out = env.rt(&["remote", "on", "--no-limit"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("Remote access is already ON (no time limit"));
    assert!(!env.paths.remote_until().exists());
    pushed_until(&mut ws, &|u| u.is_none());
    let out = env.rt(&["remote", "on", "--for", "2h"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("already ON until"));
    pushed_until(&mut ws, &|u| u.is_some_and(|t| t.abs_diff(unix_now() + 7200) <= 2));
    let out = env.rt(&["remote", "on", "--for", "1h", "--no-limit"]);
    assert_eq!(out.status.code(), Some(2));
    ws.text("list");
    ws.expect("sessions");
}

/// Write a transcript where Claude Code keeps them (under the test HOME).
fn put_transcript(env: &TestEnv, name: &str, text: &str) -> std::path::PathBuf {
    let dir = env.home.join(".claude").join("projects").join("-work-spike");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    fs::write(&path, text).unwrap();
    path
}

/// Tell rt that Claude in session 1 writes to `transcript`, as Claude's SessionStart hook does.
fn claude_started(env: &TestEnv, transcript: &std::path::Path, source: &str) {
    let payload = format!(
        r#"{{"hook_event_name":"SessionStart","source":"{source}","cwd":"/work/spike","transcript_path":{}}}"#,
        rt::json::quote(&transcript.to_string_lossy())
    );
    assert!(env.rt_with(&["hook"], &payload, &[("RT_SESSION", "1")]).status.success());
}

const RECORDED: &str = include_str!("fixtures/transcript-2.1.322.jsonl");
const AFTER_CLEAR: &str = include_str!("fixtures/transcript-2.1.322-after-clear.jsonl");
const FIRST_ID: &str = "0555ec22-80ea-4664-8335-3ccc3eb50c66";
const SECOND_ID: &str = "74eb8fb9-d355-498e-baf3-17f6655cbdce";

#[test]
fn the_agent_tab_follows_claudes_transcript() {
    let env = TestEnv::new("remote-agent");
    let mut mac = Conn::attach(&env, env.req(true, "", 24, 80));
    mac.send("echo ready-$((1+1)); sleep 60\n");
    mac.wait_for("ready-2");
    // Claude has written the first turns so far.
    let lines: Vec<&str> = RECORDED.lines().collect();
    let split = lines.iter().position(|l| l.contains("Use a sub-agent")).unwrap();
    let first = put_transcript(&env, &format!("{FIRST_ID}.jsonl"), &(lines[..split].join("\n") + "\n"));
    let remote = Remote::on(&env, &[]);
    let (mut ws, _) = remote.pair("Phone");

    ws.text("agent 1");
    assert!(ws.expect("agent_error").contains("Claude isn't running"), "no Claude yet");
    claude_started(&env, &first, "startup");
    ws.text("agent 1");
    let open = ws.expect("agent");
    assert_eq!((field(&open, "file"), field(&open, "title")), (FIRST_ID.to_string(), "Calc.py test failure fix".to_string()));
    assert!(open.contains(r#""k":"you","text":"Read calc.py"#) && open.contains(r#""name":"Edit","what":"calc.py","st":"ok","add":1,"del":1"#), "{open}");
    assert!(!open.contains("Use a sub-agent") && !open.contains("originalFile"), "{open}");

    // Claude writes more: only the new items are pushed, within about a second.
    let mut f = fs::OpenOptions::new().append(true).open(&first).unwrap();
    writeln!(f, "{}", lines[split..].join("\n")).unwrap();
    drop(f);
    let pushed = ws.expect("agent_items");
    assert!(pushed.contains("Use a sub-agent") && !pushed.contains("Read calc.py"), "{pushed}");
    let mut all = pushed;
    while !all.contains("Conversation compacted") {
        all.push_str(&ws.expect("agent_items"));
    }

    // A step's details, on tap.
    ws.text("step toolu_011qywfUZFt6vbERU4NopfWz");
    let step = ws.expect("step");
    assert!(step.contains(r#""-    return a - b","+    return a + b""#), "{step}");
    assert!(ws.expect_error("step toolu_unknown").contains("no longer available"));

    // /clear: Claude starts a new file and the tab follows it.
    let second = put_transcript(&env, &format!("{SECOND_ID}.jsonl"), AFTER_CLEAR);
    claude_started(&env, &second, "clear");
    let switched = ws.expect("agent");
    assert_eq!(field(&switched, "file"), SECOND_ID);
    assert!(switched.contains(r#""k":"cmd","name":"/clear""#) && switched.contains("ready for more"), "{switched}");

    // Past conversations of the project, newest first, and opening one read-only.
    ws.text("history 1");
    let history = ws.expect("history");
    assert_eq!(field(&history, "current"), SECOND_ID);
    let (a, b) = (history.find("Ready for more").unwrap(), history.find("Calc.py test failure fix").unwrap());
    assert!(a < b, "newest first: {history}");
    ws.text(&format!("past 1 {FIRST_ID}.jsonl"));
    let past = ws.expect("agent");
    assert!(past.contains(r#""past":true"#) && past.contains("Calc.py test failure fix"), "{past}");

    // Nothing outside Claude's projects folder, whatever the hook or the page says.
    for bad in ["../../../.ssh/id_rsa", "x.jsonl", "../-work-spike/../../../secret.jsonl"] {
        assert!(ws.expect_error(&format!("past 1 {bad}")).contains("isn't available"), "{bad}");
    }
    let outside = env.home.join("secret.jsonl");
    fs::write(&outside, RECORDED).unwrap();
    claude_started(&env, &outside, "resume");
    ws.text("agent 1");
    assert!(ws.expect("agent_error").contains("No conversation to show"));
    ws.text("agent_close");
    mac.send("\x03");
}

#[test]
fn the_agent_tab_loads_earlier_parts_on_demand() {
    let env = TestEnv::new("remote-agent-more");
    let mut mac = Conn::attach(&env, env.req(true, "", 24, 80));
    mac.send("echo ready-$((1+1)); sleep 60\n");
    mac.wait_for("ready-2");
    // The first prompt, then 1.5 MB of records the timeline skips, then the rest.
    let lines: Vec<&str> = RECORDED.lines().collect();
    let split = lines.iter().position(|l| l.contains("Create a file CHANGELOG")).unwrap();
    let filler = format!("{{\"type\":\"api-request-blob\",\"data\":\"{}\"}}\n", "x".repeat(1000)).repeat(1500);
    let text = lines[..split].join("\n") + "\n" + &filler + &lines[split..].join("\n") + "\n";
    let path = put_transcript(&env, &format!("{FIRST_ID}.jsonl"), &text);
    claude_started(&env, &path, "startup");
    let remote = Remote::on(&env, &[]);
    let (mut ws, _) = remote.pair("Phone");
    ws.text("agent 1");
    let open = ws.expect("agent");
    assert!(open.contains(r#""more":true"#) && open.contains("Create a file CHANGELOG") && !open.contains("Read calc.py"), "only the end at first");
    ws.text("agent_more");
    let more = ws.expect("agent");
    assert!(more.contains(r#""more":false"#) && more.contains("Read calc.py") && more.contains("Create a file CHANGELOG"), "then all of it");
    mac.send("\x03");
}

#[test]
fn the_slash_command_picker_gets_the_sessions_skills() {
    let env = TestEnv::new("remote-skills");
    let mut mac = Conn::attach(&env, env.req(true, "", 24, 80));
    mac.send("echo ready-$((1+1)); sleep 60\n");
    mac.wait_for("ready-2");
    // Claude Code records the skills it offers at the start of each conversation.
    let listing = r#"{"parentUuid":null,"isSidechain":false,"type":"attachment","attachment":{"type":"skill_listing","content":"- gstack: Fast headless browser for QA testing\n- plugin-dev:create-plugin: Guided end-to-end plugin creation\n- not a name: ignored\n- loop","names":["gstack","plugin-dev:create-plugin","loop"],"skillCount":3,"isInitial":true}}"#;
    let older = put_transcript(&env, &format!("{FIRST_ID}.jsonl"), &format!("{listing}\n{RECORDED}"));
    // Claude has started a new conversation but not written it yet (no prompt so far).
    let not_yet = older.with_file_name(format!("{SECOND_ID}.jsonl"));
    claude_started(&env, &not_yet, "startup");
    let remote = Remote::on(&env, &[]);
    let (mut ws, _) = remote.pair("Phone");
    ws.text("commands 1");
    let cmds = ws.expect("commands");
    assert!(cmds.contains(r#"["gstack","Fast headless browser for QA testing"]"#), "{cmds}");
    assert!(cmds.contains(r#"["plugin-dev:create-plugin","Guided end-to-end plugin creation"]"#) && cmds.contains(r#"["loop",""]"#), "{cmds}");
    assert!(!cmds.contains("not a name"), "{cmds}");
    // No Claude in the session: no skills, no error.
    ws.text("commands 9");
    assert!(ws.expect("commands").contains(r#""skills":[]"#));
    mac.send("\x03");
}

#[test]
fn a_phone_sends_a_photo_for_claude() {
    let env = TestEnv::new("remote-photo");
    let remote = Remote::on(&env, &[]);
    let (mut ws, _) = remote.pair("Phone");
    let uploads = env.paths.uploads();
    // A photo bigger than ordinary messages may be (1 MB): fine from a paired device.
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0];
    jpeg.resize(2 << 20, 7);
    ws.text(&format!("upload 1 {}", rt::ws::base64(&jpeg)));
    let up = ws.expect("uploaded");
    let path = std::path::PathBuf::from(field(&up, "path"));
    assert!(path.starts_with(&uploads) && path.extension().is_some_and(|e| e == "jpg"), "{up}");
    assert_eq!(fs::read(&path).unwrap(), jpeg);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600, "private photo");
    assert_eq!(fs::metadata(&uploads).unwrap().permissions().mode() & 0o777, 0o700, "private folder");
    assert!(fs::read_to_string(env.paths.audit_log()).unwrap().contains("\tphoto\t"));

    // Only images, whole.
    assert!(ws.expect_error(&format!("upload 1 {}", rt::ws::base64(b"#!/bin/sh\nrm -rf ~\n"))).contains("Only photos"));
    assert!(ws.expect_error("upload 1 not*base64").contains("didn't arrive whole"));

    // Photos older than 7 days are deleted (here: when the next one arrives).
    let old = uploads.join("20201201-000000-abcdef.png");
    fs::write(&old, b"x").unwrap();
    fs::File::options().write(true).open(&old).unwrap().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 86400)).unwrap();
    ws.text(&format!("upload 1 {}", rt::ws::base64(b"\x89PNG\r\n\x1a\n tiny")));
    assert!(field(&ws.expect("uploaded"), "path").ends_with(".png"));
    assert!(!old.exists(), "a week-old photo is gone");

    // Before pairing, a connection still can't send big messages.
    let mut stranger = remote.ws();
    stranger.text(&"x".repeat(2 << 20));
    stranger.wait_closed();
}

#[test]
fn the_page_is_told_when_claude_needs_you() {
    let env = TestEnv::new("remote-claude");
    let mut mac = Conn::attach(&env, env.req(true, "", 24, 80));
    mac.send("echo ready-$((1+1)); sleep 60\n");
    mac.wait_for("ready-2");
    let remote = Remote::on(&env, &[]);
    let (mut ws, _) = remote.pair("Phone");
    let first = ws.expect("sessions"); // pushed right after pairing, without asking
    assert!(first.contains("\"claude\":null"), "{first}");

    let out = env.rt_with(
        &["hook"],
        r#"{"hook_event_name":"PermissionRequest","cwd":"/w","permission_mode":"auto","tool_name":"Bash","tool_input":{"command":"rm -rf build"}}"#,
        &[("RT_SESSION", "1")],
    );
    assert!(out.status.success());
    let start = Instant::now();
    let pushed = ws.expect("sessions");
    assert!(start.elapsed() < std::time::Duration::from_secs(3), "pushed within the second");
    assert!(pushed.contains("\"state\":\"needs\"") && pushed.contains("\"activity\":\"Bash: rm -rf build\""), "{pushed}");
    assert!(pushed.contains("\"mode\":\"auto\""), "{pushed}");
    mac.send("\x03");
    mac.send("exit\n");
    mac.out.wait_closed();
}

#[test]
fn claude_alerts_reach_the_pages_and_the_polling_app() {
    let env = TestEnv::new("remote-alerts");
    let remote = Remote::on(&env, &[]);
    let (mut ws, token) = remote.pair("Phone");
    ws.text("new 24 80"); // started and typed on the phone: nobody counts as being at the Mac
    ws.expect("attached");
    let (port, host) = (remote.port, remote.host());
    let auth = format!("Authorization: Bearer {token}\r\n");
    for bad in ["", "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n"] {
        let (status, _, _) = http_get_with(port, &host, "/alerts/0", bad);
        assert!(status.contains(" 401 "), "{status}");
    }
    let (status, head, body) = http_get_with(port, &host, "/alerts", &auth);
    assert!(status.contains(" 200 ") && head.contains("Cache-Control: no-store"), "{head}");
    let body = String::from_utf8_lossy(&body).into_owned();
    assert!(body.ends_with(r#""working":[],"alerts":[]}"#), "{body}");
    let next = num_field(&body, "next").expect("next");
    let poll = |next: u64| {
        let (host, auth) = (host.clone(), auth.clone());
        std::thread::spawn(move || http_get_with(port, &host, &format!("/alerts/{next}"), &auth))
    };
    // Claude starting to work wakes the app's poll, without an alert (it keeps listening).
    let waiting = poll(next);
    let out = env.rt_with(&["hook"], r#"{"hook_event_name":"UserPromptSubmit","cwd":"/w/app","prompt":"build it"}"#, &[("RT_SESSION", "1")]);
    assert!(out.status.success());
    let (_, _, polled) = waiting.join().unwrap();
    let polled = String::from_utf8_lossy(&polled).into_owned();
    assert!(polled.contains(r#""working":["1@"#) && polled.ends_with(r#""alerts":[]}"#), "{polled}");
    let next = num_field(&polled, "next").expect("next");
    assert_eq!(next, num_field(&body, "next").unwrap() + 1, "{polled}");
    // The app waits for the next alert while the page is connected too.
    let poll = poll(next);
    let out = env.rt_with(
        &["hook"],
        r#"{"hook_event_name":"PermissionRequest","cwd":"/w/app","tool_name":"Bash","tool_input":{"command":"rm -rf build"}}"#,
        &[("RT_SESSION", "1")],
    );
    assert!(out.status.success());
    let alert = ws.expect("alert");
    for part in [r#""session":1,"#, r#""kind":"needs""#, r#""title":"Claude needs you · app""#, r#""body":"rm -rf build""#] {
        assert!(alert.contains(part), "{part} in {alert}");
    }
    let (status, _, polled) = poll.join().unwrap();
    let polled = String::from_utf8_lossy(&polled);
    assert!(status.contains(" 200 ") && polled.contains(r#""kind":"needs""#), "{polled}");
    // Waiting for the user is not working: the alert and the end of work come together.
    assert!(polled.contains(r#""working":[]"#), "{polled}");
    assert_eq!(num_field(&polled, "next"), Some(next + 2), "{polled}");
    ws.input("exit\r");
    ws.expect("exit");
}

#[test]
fn the_app_browses_and_downloads_the_files_of_a_sessions_folder() {
    let env = TestEnv::new("remote-files");
    let proj = env.home.join("proj");
    fs::create_dir_all(proj.join("src")).unwrap();
    fs::write(proj.join("notes é.md"), "# hello\n").unwrap();
    let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(proj.join("src/data.bin"), &data).unwrap();
    fs::write(proj.join(".env"), "X=1\n").unwrap();
    fs::write(env.home.join("secret.txt"), "no\n").unwrap();
    std::os::unix::fs::symlink(env.home.join("secret.txt"), proj.join("escape")).unwrap();

    let remote = Remote::on(&env, &[]);
    let (mut ws, token) = remote.pair("Phone");
    ws.text("new 24 80"); // starts in the home folder
    ws.expect("attached");
    ws.input("cd proj; echo in-$((40+2))\r");
    ws.wait_output("in-42");
    let end = Instant::now() + TIMEOUT;
    let list = loop {
        ws.text("list");
        let list = ws.expect("sessions");
        if list.contains(r#"{"id":1,"#) {
            break list;
        }
        assert!(Instant::now() < end, "session 1 never listed: {list}");
    };
    let created = num_field(&list[list.find(r#"{"id":1,"#).unwrap()..], "created").unwrap();
    let key = format!("1@{created}");
    let (port, host) = (remote.port, remote.host());
    let auth = format!("Authorization: Bearer {token}\r\n");
    let get = |path: &str| {
        let (status, head, body) = http_get_with(port, &host, path, &auth);
        (status, head, body)
    };

    assert!(http_get(port, &host, &format!("/files/{key}/")).0.contains(" 401 "), "the device token is required");
    // The folder the shell is in now (it followed `cd`), hidden files included, links out of it left out.
    let (status, head, body) = get(&format!("/files/{key}"));
    let body = String::from_utf8_lossy(&body).into_owned();
    assert!(status.contains(" 200 ") && head.contains("Cache-Control: no-store"), "{head}");
    assert!(body.starts_with(r#"{"path":"~/proj","total":3,"entries":["#), "{body}");
    for part in [r#"{"name":"src","dir":true,"size":0,"mtime":"#, r#"{"name":"notes é.md","dir":false,"size":8,"#, r#"{"name":".env","#] {
        assert!(body.contains(part), "{part} in {body}");
    }
    assert!(!body.contains("escape"), "{body}");
    let (_, _, sub) = get(&format!("/files/{key}/src/"));
    assert!(String::from_utf8_lossy(&sub).starts_with(r#"{"path":"~/proj/src","total":1,"#));

    // A file, whole, and never shown as a page.
    let (status, head, got) = get(&format!("/file/{key}/src/data.bin"));
    assert!(status.contains(" 200 ") && head.contains("Content-Length: 300000\r\n"), "{head}");
    for h in ["Content-Type: application/octet-stream", "Content-Disposition: attachment", "Content-Security-Policy: sandbox", "no-store"] {
        assert!(head.contains(h), "{h} in {head}");
    }
    assert!(got == data, "the file arrives whole");
    let (status, _, got) = get(&format!("/file/{key}/notes%20%C3%A9.md"));
    assert!(status.contains(" 200 ") && got == b"# hello\n", "{status}");

    // Nothing outside the folder, nothing that isn't a file, nothing from a session since replaced.
    for (path, why) in [
        (format!("/file/{key}/../secret.txt"), "inside the session's folder"),
        (format!("/file/{key}/src/%2E%2E/%2E%2E/secret.txt"), "inside the session's folder"),
        (format!("/file/{key}/escape"), "outside the session's folder"),
        (format!("/file/{key}/src"), "a folder"),
        (format!("/files/{key}/notes%20%C3%A9.md"), "not a folder"),
        (format!("/file/{key}/nope"), "isn't there anymore"),
        (format!("/file/{key}/%ZZ"), "isn't valid"),
        (format!("/files/1@{}/", created + 1), "ended"),
        ("/files/1/".to_string(), "isn't known"),
    ] {
        let (status, _, body) = get(&path);
        let body = String::from_utf8_lossy(&body);
        assert!(status.contains(" 404 ") && body.contains(why), "{path}: {status} {body}");
    }
    let audit = fs::read_to_string(env.paths.audit_log()).unwrap();
    assert!(audit.contains("\tPhone\t1\tfile\t~/proj/src/data.bin\n"), "{audit}");
    assert_eq!(audit.matches("\tfile\t").count(), 2, "downloads only: {audit}");
    ws.input("exit\r");
    ws.expect("exit");
}

#[test]
fn a_device_ends_one_session_only() {
    let env = TestEnv::new("remote-kill");
    let remote = Remote::on(&env, &[]);
    let (mut ws, _) = remote.pair("Phone");
    ws.text("new 24 80");
    ws.expect("attached");
    ws.text("new 24 80"); // opening another detaches the first
    ws.expect("attached");
    let end = Instant::now() + TIMEOUT;
    let list = loop {
        ws.text("list");
        let list = ws.expect("sessions");
        if list.contains(r#"{"id":2,"#) {
            break list;
        }
        assert!(Instant::now() < end, "session 2 never listed: {list}");
    };
    let created = num_field(&list[list.find(r#"{"id":1,"#).expect("session 1")..], "created").unwrap();

    // A stale tap (the number now names another session) ends nothing.
    ws.text(&format!("kill 1 {}", created + 1));
    assert!(ws.expect("error").contains("changed on the Mac"));
    ws.text(&format!("kill 9 {created}"));
    assert!(ws.expect("error").contains("already ended"));

    ws.text(&format!("kill 1 {created}"));
    assert!(ws.expect("killed").contains(r#""id":1"#));
    let ids = || String::from_utf8_lossy(&env.rt(&["ls"]).stdout).lines().skip(1).filter_map(|l| l.split_whitespace().next().map(String::from)).collect::<Vec<_>>();
    env.wait_until("session 1 ended, session 2 kept", || ids() == ["2"]);
    let audit = fs::read_to_string(env.paths.audit_log()).unwrap();
    assert!(audit.contains("\tPhone\t1\tkill\t"), "{audit}");
    ws.input("exit\r");
    ws.expect("exit");
}

#[test]
fn the_session_order_arranged_on_a_device_is_shared() {
    let env = TestEnv::new("remote-order");
    let remote = Remote::on(&env, &[]);
    let (mut ws, _) = remote.pair("Phone");
    ws.text("new 24 80");
    ws.expect("attached");
    ws.text("new 24 80");
    ws.expect("attached");
    let end = Instant::now() + TIMEOUT;
    let list = loop {
        ws.text("list");
        let list = ws.expect("sessions");
        if list.contains(r#"{"id":2,"#) {
            break list;
        }
        assert!(Instant::now() < end, "session 2 never listed: {list}");
    };
    assert!(list.contains(r#""order":[]"#), "nothing arranged yet: {list}");
    let created = |id: u32| num_field(&list[list.find(&format!(r#"{{"id":{id},"#)).unwrap()..], "created").unwrap();
    let (one, two) = (format!("1@{}", created(1)), format!("2@{}", created(2)));

    // Malformed keys are dropped; a session that isn't there stays out of the list.
    ws.text(&format!("order {two} {one} 9@5 bogus 1@x @3"));
    let arranged = format!(r#""order":["{two}","{one}"]"#);
    let pushed = |ws: &mut Ws, want: &str| {
        let end = Instant::now() + TIMEOUT;
        loop {
            let list = ws.expect("sessions");
            if list.contains(want) {
                return;
            }
            assert!(Instant::now() < end, "never pushed {want}: {list}");
        }
    };
    pushed(&mut ws, &arranged);
    assert_eq!(fs::read_to_string(env.paths.remote_order()).unwrap(), format!("{two}\n{one}\n9@5\n"));

    // Another device gets the same order.
    assert!(env.rt(&["remote", "pair"]).status.success());
    let (mut other, _) = remote.pair("iPad");
    pushed(&mut other, &arranged);

    // No key: back to the order by status, for everyone.
    ws.text("order");
    pushed(&mut other, r#""order":[]"#);
    assert_eq!(fs::read_to_string(env.paths.remote_order()).unwrap(), "");
}

#[test]
fn a_device_answers_and_talks_to_claude_without_opening_the_terminal() {
    let env = TestEnv::new("remote-answer");
    let mut mac = Conn::attach(&env, env.req(true, "", 24, 80));
    // Stand-in for Claude asking: its menu on screen, then `cat` echoing whatever is typed.
    mac.send("printf 'Do you want to proceed?\\n \\342\\235\\257 1. Yes\\n   2. No\\n'; cat\n");
    mac.wait_for("2. No");
    let out = env.rt_with(
        &["hook"],
        r#"{"hook_event_name":"PermissionRequest","cwd":"/w","tool_name":"Bash","tool_input":{"command":"rm -rf build"}}"#,
        &[("RT_SESSION", "1")],
    );
    assert!(out.status.success());
    let remote = Remote::on(&env, &[]);
    let (mut ws, _) = remote.pair("Phone");
    let mut list = ws.expect("sessions");
    let end = Instant::now() + TIMEOUT;
    while !list.contains("\"menu\":{") {
        assert!(Instant::now() < end, "menu never pushed: {list}");
        list = ws.expect("sessions");
    }
    assert!(list.contains(r#""options":[["1","Yes"],["2","No"]]"#), "{list}");
    assert!(list.contains(r#""request":{"command":"rm -rf build"}"#) && list.contains(r#""need":"permission""#), "{list}");
    let sig = field(&list, "sig");

    // A tap made for another menu is refused and types nothing.
    ws.text("answer 1 0000000000000000 1");
    let err = ws.expect("error");
    assert!(err.contains("question changed"), "{err}");
    // The right one types the option's key.
    ws.text(&format!("answer 1 {sig} 1"));
    assert!(ws.expect("answered").contains("1. Yes"));
    env.wait_until("key typed", || String::from_utf8_lossy(&env.rt(&["screen", "1"]).stdout).lines().any(|l| l.trim() == "1"));

    // A message typed as the user: text, then Enter as a separate keystroke.
    ws.text("say 1 hello from the phone");
    assert!(ws.expect("said").contains("\"at\":"));
    // (the "1" typed above is still on that line: `cat` echoes the whole line back)
    mac.wait_for("1hello from the phone\r\n1hello from the phone");
    ws.text("stop 1");
    ws.expect("stopped");

    let audit = fs::read_to_string(env.paths.audit_log()).unwrap();
    assert!(audit.contains("\tPhone\t1\tanswer\t1. Yes"), "{audit}");
    assert!(audit.contains("\tsay\thello from the phone") && audit.contains("\tstop\t"), "{audit}");
    mac.send("\x03"); // end `cat`
    mac.send("exit\n");
    mac.out.wait_closed();
}
