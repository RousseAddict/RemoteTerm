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
        ws.expect("ready");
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
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(TIMEOUT)).unwrap();
    write!(s, "GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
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
            n => {
                f.push(0x80 | 126);
                f.extend_from_slice(&(n as u16).to_be_bytes());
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
    let (status, _, body) = http_get(port, &remote.host(), "/xterm.js");
    assert!(status.contains("200") && body.len() > 100_000);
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
    ws.input("echo \"hi-$((1+1)) [$TERM] $(stty size)\"\r");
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
