//! Remote access: a small HTTP/WebSocket server so a phone or a browser on the same Wi-Fi
//! can attach to rt sessions.
//!
//! - It is its own process (`rt remote serve`) and runs only while remote access is on. The
//!   session daemon never touches the network; `rt remote off` stops this process, which closes
//!   the port and disconnects every device. Sessions keep running.
//! - Only this Mac and peers on the local network (the subnet of an `en*` interface: Wi-Fi or
//!   Ethernet) are served. VPN interfaces are not (that would need HTTPS).
//! - A device pairs once with a one-time code (QR code or typed), then authenticates with a
//!   random token kept in the page's storage. Host and Origin are checked on every request, so
//!   other websites and DNS-rebinding tricks can't reach it.
//! - Plain HTTP: traffic is not encrypted on the Wi-Fi. Home network only.
//! - While on, it keeps the Mac from idle-sleeping (`caffeinate -i`, ends with the server).
//! - Optional auto-off time (`--for 2h`) in `remote.until`: the server exits when it's reached.
//!   It can be changed while on, from the Mac (`rt remote on --for/--no-limit`) or from a paired
//!   device (`time add SECS`, `time none`).
//! - Claude alerts (`alerts`) are pushed to pages as `alert` messages; the iPhone app, asleep
//!   in the background, polls `GET /alerts/N` with its device token instead.
//! - The iPhone app's file browser lists and downloads the files of a session's folder
//!   (`GET /files/…`, `GET /file/…`, with its device token; `files.rs`).
use crate::{agent, claude, client, files, json};
use crate::paths::Paths;
use crate::proto::{self, AttachReq, ClientKind, Dec};
use crate::alerts;
use crate::ws::{self, Message, json_str};
use crate::{lock, pty};
use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const DEFAULT_PORT: u16 = 7681;
/// A pairing code is valid for 10 minutes and for one device.
pub const PAIR_TTL_SECS: u64 = 600;
/// Longest time a device can add to the auto-off time at once.
const MAX_TIME_ADD: u64 = 24 * 3600;
/// Wrong codes allowed before the current code is cancelled.
const PAIR_MAX_FAILURES: u32 = 5;
/// Pairing codes avoid look-alike characters (0/O, 1/I/L, U).
const PAIR_ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTVWXYZ";
const PAIR_LEN: usize = 8;
const MAX_CONNECTIONS: usize = 16;
const MAX_MESSAGE: usize = 1 << 20;
/// Paired devices may send bigger messages: a photo for Claude (base64 of up to 8 MB).
const MAX_DEVICE_MESSAGE: usize = 12 << 20;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Time a connected page has to authenticate or pair (someone may be typing a code).
const AUTH_TIMEOUT: Duration = Duration::from_secs(180);
/// Browsers answer pings by themselves, so a silent connection for this long is dead.
const IDLE_TIMEOUT: Duration = Duration::from_secs(75);
const PING_EVERY: Duration = Duration::from_secs(25);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// How often a connected page's session list is refreshed (sent only when it changed).
const PUSH_EVERY: Duration = Duration::from_secs(1);
/// Longest wait of `GET /alerts/N` (the iPhone app polls it while in the background).
const ALERTS_WAIT: Duration = Duration::from_secs(25);
/// Most sessions an arranged order keeps.
const MAX_ORDER: usize = 500;

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

macro_rules! log {
    ($($arg:tt)*) => { eprintln!("[{}] {}", now(), format!($($arg)*)) };
}

fn other(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

// ---------------------------------------------------------------------------------------------
// Small helpers: randomness, private files, time

fn random_bytes(n: usize) -> io::Result<Vec<u8>> {
    let mut b = vec![0u8; n];
    File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b)
}

fn new_token() -> io::Result<String> {
    Ok(random_bytes(32)?.iter().map(|b| format!("{b:02x}")).collect())
}

fn new_code() -> io::Result<String> {
    let mut code = String::new();
    while code.len() < PAIR_LEN {
        for b in random_bytes(16)? {
            // Rejection sampling keeps every character equally likely.
            if (b as usize) < 256 - 256 % PAIR_ALPHABET.len() && code.len() < PAIR_LEN {
                code.push(PAIR_ALPHABET[b as usize % PAIR_ALPHABET.len()] as char);
            }
        }
    }
    Ok(code)
}

/// `ABCD2345` → `ABCD-2345`.
pub fn format_code(code: &str) -> String {
    let (a, b) = code.split_at(code.len() / 2);
    format!("{a}-{b}")
}

fn normalize_code(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_uppercase()).collect()
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Write a file readable only by the user, atomically.
fn write_private(path: &Path, data: &str) -> io::Result<()> {
    let tmp = path.with_file_name(format!("{}.tmp", path.file_name().and_then(|n| n.to_str()).unwrap_or("rt")));
    {
        let mut f = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(data.as_bytes())?;
    }
    fs::rename(&tmp, path)
}

fn remove_if_exists(path: &Path) {
    let _ = fs::remove_file(path);
}

/// Format a Unix time in local time with `strftime`.
pub fn local_time(ts: u64, fmt: &str) -> String {
    let Ok(cfmt) = CString::new(fmt) else { return String::new() };
    unsafe {
        let t = ts as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        let mut buf = [0u8; 64];
        let n = libc::strftime(buf.as_mut_ptr().cast(), buf.len(), cfmt.as_ptr(), &tm);
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }
}

/// When the time limit ends, as read by a person at `now`: `14:20` today, `tomorrow 14:20`, else
/// with the day (`Sun Jan 3 14:20`), and the year when it's more than half a year away.
pub fn until_text(t: u64, now: u64) -> String {
    let day = |ts| local_time(ts, "%Y-%m-%d");
    let time = local_time(t, "%H:%M");
    if day(t) == day(now) {
        return time;
    }
    if day(t) == day(now + 86400) {
        return format!("tomorrow {time}");
    }
    let fmt = if t > now + 183 * 86400 { "%a %b %e %Y %H:%M" } else { "%a %b %e %H:%M" };
    local_time(t, fmt).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `90s`, `30m`, `2h`, `1h30m`, `1d`; a bare number means minutes.
pub fn parse_duration(s: &str) -> Option<u64> {
    let (mut total, mut num, mut any) = (0u64, String::new(), false);
    for c in s.chars() {
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        let n: u64 = num.parse().ok()?;
        num.clear();
        let unit = match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86400,
            _ => return None,
        };
        total = total.checked_add(n.checked_mul(unit)?)?;
        any = true;
    }
    if !num.is_empty() {
        total = total.checked_add(num.parse::<u64>().ok()?.checked_mul(60)?)?;
        any = true;
    }
    (any && total > 0).then_some(total)
}

// ---------------------------------------------------------------------------------------------
// Paired devices and pairing codes (files in ~/.rt, private to the user)

pub struct Device {
    pub token: String,
    pub created: u64,
    pub name: String,
}

pub fn load_devices(paths: &Paths) -> Vec<Device> {
    let text = fs::read_to_string(paths.remote_devices()).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let mut f = l.splitn(3, '\t');
            let token = f.next()?.to_string();
            let created = f.next()?.parse().ok()?;
            let name = f.next().unwrap_or("").to_string();
            (token.len() >= 32).then_some(Device { token, created, name })
        })
        .collect()
}

fn save_devices(paths: &Paths, devices: &[Device]) -> io::Result<()> {
    let text: String = devices.iter().map(|d| format!("{}\t{}\t{}\n", d.token, d.created, d.name)).collect();
    write_private(&paths.remote_devices(), &text)
}

/// Forget one device (1-based number as listed by `rt remote devices`) or `all`.
/// A connected device is disconnected within a couple of seconds.
pub fn forget(paths: &Paths, which: &str) -> io::Result<Vec<String>> {
    let mut devices = load_devices(paths);
    let removed: Vec<Device> = if which == "all" {
        std::mem::take(&mut devices)
    } else {
        let n: usize = which.parse().map_err(|_| other(format!("'{which}' is not a device number (see `rt remote devices`)")))?;
        if n == 0 || n > devices.len() {
            return Err(other(format!("no device number {n} (see `rt remote devices`)")));
        }
        vec![devices.remove(n - 1)]
    };
    save_devices(paths, &devices)?;
    Ok(removed.into_iter().map(|d| d.name).collect())
}

/// Create a fresh one-time pairing code (replacing any previous one).
pub fn new_pairing(paths: &Paths) -> io::Result<String> {
    paths.ensure()?;
    let code = new_code()?;
    write_private(&paths.remote_pair(), &format!("{code}\t{}\n", now() + PAIR_TTL_SECS))?;
    Ok(code)
}

fn current_pairing(paths: &Paths) -> Option<String> {
    let text = fs::read_to_string(paths.remote_pair()).ok()?;
    let (code, expiry) = text.trim().split_once('\t')?;
    (expiry.parse::<u64>().ok()? > now()).then(|| code.to_string())
}

// ---------------------------------------------------------------------------------------------
// Network: which peers and host names are accepted, and the URLs to show

/// IPv4 address and netmask of each up Wi-Fi/Ethernet interface (`en*` on macOS).
fn lan_interfaces() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    let mut out = Vec::new();
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) != 0 {
            return out;
        }
        let mut p = ifap;
        while !p.is_null() {
            let ifa = &*p;
            p = ifa.ifa_next;
            if ifa.ifa_addr.is_null() || ifa.ifa_netmask.is_null() || (*ifa.ifa_addr).sa_family as i32 != libc::AF_INET {
                continue;
            }
            if ifa.ifa_flags & libc::IFF_UP as libc::c_uint == 0 {
                continue;
            }
            let name = CStr::from_ptr(ifa.ifa_name).to_string_lossy();
            if !(name.starts_with("en") || name.starts_with("eth") || name.starts_with("wl")) {
                continue;
            }
            let addr = &*(ifa.ifa_addr as *const libc::sockaddr_in);
            let mask = &*(ifa.ifa_netmask as *const libc::sockaddr_in);
            out.push((Ipv4Addr::from(u32::from_be(addr.sin_addr.s_addr)), Ipv4Addr::from(u32::from_be(mask.sin_addr.s_addr))));
        }
        libc::freeifaddrs(ifap);
    }
    out
}

/// This Mac, or a device on the same Wi-Fi/Ethernet subnet.
pub fn peer_allowed(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || lan_interfaces().iter().any(|(a, m)| u32::from(*a) & u32::from(*m) == u32::from(v4) & u32::from(*m))
        }
        IpAddr::V6(v6) => v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| peer_allowed(IpAddr::V4(v4))),
    }
}

/// Host names a browser on the LAN legitimately uses: `<mac>.local`, an IP address, `localhost`.
/// Anything else (e.g. `evil.example` resolving to our IP: DNS rebinding) is refused.
pub fn host_allowed(host: &str) -> bool {
    if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c)) {
        return false;
    }
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => match host.rsplit_once(':') {
            Some((h, port)) if port.chars().all(|c| c.is_ascii_digit()) => h,
            _ => host,
        },
    };
    let lower = name.to_ascii_lowercase();
    lower == "localhost" || (lower.ends_with(".local") && lower.len() > 6) || lower.parse::<IpAddr>().is_ok()
}

/// The Mac's Bonjour name (`my-mac.local`), stable across Wi-Fi address changes.
fn bonjour_name() -> Option<String> {
    let out = Command::new("/usr/sbin/scutil").args(["--get", "LocalHostName"]).output().ok()?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_ascii_lowercase();
    (out.status.success() && !name.is_empty()).then(|| format!("{name}.local"))
}

pub struct Urls {
    /// Preferred URL (Bonjour name), or the IP one if there is no Bonjour name.
    pub main: String,
    /// By IP address, if the Mac is on a Wi-Fi/Ethernet network.
    pub ip: Option<String>,
    pub on_lan: bool,
}

/// Every address a device can reach this server by: the Bonjour name, then each Wi-Fi/Ethernet
/// IPv4 address (link-local ones left out), as `host:port`. The iPhone app keeps them and tries
/// the others when one doesn't answer: a `.local` name doesn't resolve through a VPN.
pub fn mac_addresses(port: u16) -> Vec<String> {
    let mut out: Vec<String> = bonjour_name().into_iter().map(|n| format!("{n}:{port}")).collect();
    for (a, _) in lan_interfaces() {
        let addr = format!("{a}:{port}");
        if !a.is_link_local() && !out.contains(&addr) {
            out.push(addr);
        }
    }
    out
}

pub fn urls(port: u16) -> Urls {
    let ip = lan_interfaces().first().map(|(a, _)| format!("http://{a}:{port}"));
    let main = bonjour_name().map(|n| format!("http://{n}:{port}")).or_else(|| ip.clone()).unwrap_or(format!("http://localhost:{port}"));
    Urls { on_lan: ip.is_some(), ip: ip.filter(|i| *i != main), main }
}

/// The link inside the pairing QR code: all upper case, so the QR code can use its compact
/// alphanumeric mode (smaller code). Host names are case-insensitive; `/P/CODE` redirects to the
/// page with the code in its `#fragment`.
pub fn pairing_link(url: &str, code: &str) -> String {
    format!("{}/P/{code}", url.to_ascii_uppercase())
}

/// A QR code drawn with background colours, two spaces per module (about square). Block
/// characters would be smaller, but Terminal.app leaves gaps between their rows, which breaks
/// scanning; background colour always fills the whole cell. Returns the text and its height.
pub fn qr_text(data: &str) -> Option<(String, usize)> {
    let qr = qrcodegen::QrCode::encode_text(data, qrcodegen::QrCodeEcc::Low).ok()?;
    let (n, border) = (qr.size(), 2);
    let mut s = String::new();
    for y in -border..n + border {
        s.push_str("  ");
        let mut current = None;
        for x in -border..n + border {
            let dark = qr.get_module(x, y);
            if current != Some(dark) {
                s.push_str(if dark { "\x1b[40m" } else { "\x1b[107m" });
                current = Some(dark);
            }
            s.push_str("  ");
        }
        s.push_str("\x1b[0m\n");
    }
    Some((s, (n + 2 * border) as usize))
}

// ---------------------------------------------------------------------------------------------
// Toggle: start / stop / status (used by the CLI)

/// What the running server reports in `remote.state`.
pub struct State {
    pub pid: i32,
    pub port: u16,
    pub started: u64,
    pub connected: usize,
    pub until: Option<u64>,
}

fn is_running(paths: &Paths) -> bool {
    let Ok(f) = OpenOptions::new().write(true).open(paths.remote_lock()) else { return false };
    // The server holds an exclusive lock for its whole life.
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) != 0 }
}

fn read_state(paths: &Paths) -> Option<State> {
    let text = fs::read_to_string(paths.remote_state()).ok()?;
    let get = |k: &str| text.lines().find_map(|l| l.strip_prefix(k).and_then(|v| v.strip_prefix('=')));
    Some(State {
        pid: get("pid")?.parse().ok()?,
        port: get("port")?.parse().ok()?,
        started: get("started").and_then(|v| v.parse().ok()).unwrap_or(0),
        connected: get("connected").and_then(|v| v.parse().ok()).unwrap_or(0),
        until: read_until(paths),
    })
}

/// The auto-off time (Unix time), if there is one.
fn read_until(paths: &Paths) -> Option<u64> {
    fs::read_to_string(paths.remote_until()).ok().and_then(|v| v.trim().parse().ok())
}

/// What `rt remote on` does with the auto-off time.
pub enum TimeLimit {
    /// Keep the current one (none if remote access was off).
    Keep,
    /// Turn off at this Unix time.
    At(u64),
    /// Stay on until `rt remote off`.
    Never,
}

/// The running server's state, or None if remote access is off.
pub fn status(paths: &Paths) -> Option<State> {
    if is_running(paths) { read_state(paths) } else { None }
}

/// Turn remote access on: start `rt remote serve` in the background (if not already running)
/// and wait until it listens. If it's already on, only the time limit changes (devices stay
/// connected). Returns true if it was already on.
pub fn start(paths: &Paths, exe: &Path, port: u16, limit: TimeLimit) -> io::Result<bool> {
    paths.ensure()?;
    let running = is_running(paths);
    match limit {
        TimeLimit::At(t) => write_private(&paths.remote_until(), &format!("{t}\n"))?,
        TimeLimit::Keep if running => {}
        TimeLimit::Keep | TimeLimit::Never => remove_if_exists(&paths.remote_until()),
    }
    if running {
        return Ok(true);
    }
    let log = OpenOptions::new().create(true).append(true).open(paths.remote_log())?;
    let mut cmd = Command::new(exe);
    cmd.args(["remote", "serve", "--port", &port.to_string()])
        .env("RT_DIR", &paths.dir)
        .env_remove("RT_SESSION")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid(); // survives the terminal window it was started from
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    for _ in 0..250 {
        if read_state(paths).is_some_and(|s| s.pid == child.id() as i32) {
            return Ok(false);
        }
        if child.try_wait()?.is_some() {
            let log = fs::read_to_string(paths.remote_log()).unwrap_or_default();
            let last = log.lines().last().unwrap_or("").to_string();
            return Err(other(format!("the remote server stopped: {last}")));
        }
        thread::sleep(Duration::from_millis(20));
    }
    Err(other(format!("the remote server did not start (see {})", paths.remote_log().display())))
}

/// Turn remote access off. Returns the number of devices that were connected, or None if it
/// was already off.
pub fn stop(paths: &Paths) -> io::Result<Option<usize>> {
    let state = status(paths);
    if let Some(st) = &state {
        unsafe { libc::kill(st.pid, libc::SIGTERM) };
        for i in 0..150 {
            if !is_running(paths) {
                break;
            }
            if i == 100 {
                unsafe { libc::kill(st.pid, libc::SIGKILL) };
            }
            thread::sleep(Duration::from_millis(20));
        }
        if is_running(paths) {
            return Err(other(format!("the remote server (pid {}) did not stop", st.pid)));
        }
    }
    for p in [paths.remote_state(), paths.remote_until(), paths.remote_pair()] {
        remove_if_exists(&p);
    }
    Ok(state.map(|s| s.connected))
}

// ---------------------------------------------------------------------------------------------
// The server

struct Ctx {
    paths: Paths,
    exe: PathBuf,
    port: u16,
    started: u64,
    active: AtomicUsize,
    next_conn: AtomicU64,
    /// Authenticated WebSocket connections: device token + a handle to disconnect it.
    devices_online: Mutex<HashMap<u64, (String, TcpStream)>>,
    /// Wrong pairing attempts against the current code: (code, count).
    pair_failures: Mutex<(String, u32)>,
    /// The last Claude alerts (see `alerts`), and a signal when one is added.
    alerts: Mutex<alerts::Log>,
    new_alert: Condvar,
}

impl Ctx {
    fn write_state(&self) {
        let connected = lock(&self.devices_online).len();
        let text = format!("pid={}\nport={}\nstarted={}\nconnected={connected}\n", std::process::id(), self.port, self.started);
        if let Err(e) = write_private(&self.paths.remote_state(), &text) {
            log!("cannot write {}: {e}", self.paths.remote_state().display());
        }
    }
}

/// Decrements the active-connection count when a handler ends.
struct ActiveGuard(Arc<Ctx>);
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// `rt remote serve`: run the server in the foreground until stopped or the auto-off time.
pub fn serve(paths: &Paths, exe: &Path, port: u16) -> io::Result<()> {
    paths.ensure()?;
    unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
    let lockfile = OpenOptions::new().create(true).truncate(false).write(true).open(paths.remote_lock())?;
    if unsafe { libc::flock(lockfile.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(other("remote access is already on"));
    }
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).map_err(|e| other(format!("cannot listen on port {port}: {e}")))?;
    agent::clean_uploads(&paths.uploads());
    let port = listener.local_addr()?.port();
    let ctx = Arc::new(Ctx {
        paths: paths.clone(),
        exe: exe.to_path_buf(),
        port,
        started: now(),
        active: AtomicUsize::new(0),
        next_conn: AtomicU64::new(1),
        devices_online: Mutex::new(HashMap::new()),
        pair_failures: Mutex::new((String::new(), 0)),
        alerts: Mutex::new(alerts::Log::default()),
        new_alert: Condvar::new(),
    });
    keep_awake();
    ctx.write_state();
    log!("remote access on: port {port}, pid {}", std::process::id());

    {
        let ctx = ctx.clone();
        thread::spawn(move || watchdog(ctx));
    }
    {
        let ctx = ctx.clone();
        thread::spawn(move || watch_claude(ctx));
    }
    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        let Ok(peer) = stream.peer_addr() else { continue };
        if !peer_allowed(peer.ip()) {
            log!("refused {peer}: not on the local network");
            continue;
        }
        if ctx.active.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
            log!("refused {peer}: too many connections");
            continue;
        }
        ctx.active.fetch_add(1, Ordering::SeqCst);
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _guard = ActiveGuard(ctx.clone());
            if let Err(e) = handle(&ctx, stream, peer)
                && !matches!(e.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe) {
                    log!("{peer}: {e}");
                }
        });
    }
    Ok(())
}

/// Hold a "no idle sleep" assertion for as long as this process lives.
fn keep_awake() {
    let caffeinate = Path::new("/usr/bin/caffeinate");
    if caffeinate.exists() {
        let pid = std::process::id().to_string();
        let spawned = Command::new(caffeinate).args(["-i", "-w", &pid]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        if let Err(e) = spawned {
            log!("caffeinate failed: {e} (the Mac may sleep while remote access is on)");
        }
    }
}

/// Auto-off time, and disconnecting devices that were forgotten (`rt remote forget`).
fn watchdog(ctx: Arc<Ctx>) {
    loop {
        thread::sleep(Duration::from_secs(1));
        if read_until(&ctx.paths).is_some_and(|t| now() >= t) {
            log!("remote access: time is up, turning off");
            for p in [ctx.paths.remote_state(), ctx.paths.remote_until(), ctx.paths.remote_pair()] {
                remove_if_exists(&p);
            }
            std::process::exit(0);
        }
        let tokens: Vec<String> = load_devices(&ctx.paths).into_iter().map(|d| d.token).collect();
        for (token, stream) in lock(&ctx.devices_online).values() {
            if !tokens.contains(token) {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
    }
}

/// Turns changes of Claude's state into alerts, once for every device.
fn watch_claude(ctx: Arc<Ctx>) {
    let mut watcher = alerts::Watcher::default();
    loop {
        // No daemon yet = no sessions (so the first states of new ones count as changes); any
        // other failure is skipped rather than taken for an empty list.
        let reply = match client::request(&ctx.paths, proto::LIST, "") {
            Ok(r) => Some(r),
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => Some(String::new()),
            Err(_) => None,
        };
        if let Some(reply) = reply {
            let new = watcher.check(&reply, now());
            let mut log = lock(&ctx.alerts);
            let changed = !new.is_empty();
            for a in new {
                log!("alert: session {} {}", a.session, a.kind);
                log.push(a);
            }
            if log.set_working(watcher.working()) || changed {
                ctx.new_alert.notify_all();
            }
        }
        thread::sleep(PUSH_EVERY);
    }
}

/// `GET /alerts` (at once) and `GET /alerts/N` (once something changed after N, or after
/// `ALERTS_WAIT`), for the iPhone app while it runs in the background:
/// `{"next":N,"working":["id@created",…],"alerts":[…]}`, the alerts after N and the sessions
/// Claude is working in (the app stops listening when none is left). A paired device's token is
/// required: `Authorization: Bearer TOKEN`.
fn alerts_request(ctx: &Ctx, w: &mut TcpStream, req: &ws::Request, peer: SocketAddr) -> io::Result<()> {
    if device_of(ctx, req).is_none() {
        log!("refused alerts for {peer}: unknown device token");
        return ws::respond(w, 401, "Unauthorized", "text/plain", &[], b"not paired\n");
    }
    let after = match req.path.strip_prefix("/alerts/") {
        Some(n) => match n.parse::<u64>() {
            Ok(n) => Some(n),
            Err(_) => return ws::respond(w, 404, "Not Found", "text/plain", &[], b"not found\n"),
        },
        None => None,
    };
    let mut log = lock(&ctx.alerts);
    if let Some(after) = after {
        let end = std::time::Instant::now() + ALERTS_WAIT;
        while log.last_id() <= after {
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            log = ctx.new_alert.wait_timeout(log, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
    let items: Vec<String> = after.map(|a| log.after(a)).unwrap_or_default().iter().map(alerts::Alert::to_json).collect();
    let working: Vec<String> = log.working().iter().map(|k| json::quote(k)).collect();
    let body = format!(r#"{{"next":{},"working":[{}],"alerts":[{}]}}"#, log.last_id(), working.join(","), items.join(","));
    drop(log);
    ws::respond(w, 200, "OK", "application/json", &[("Cache-Control", "no-store")], body.as_bytes())
}

/// The paired device whose token the request carries (`Authorization: Bearer TOKEN`).
fn device_of(ctx: &Ctx, req: &ws::Request) -> Option<Device> {
    let token = req.header("authorization").and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("");
    if token.is_empty() {
        return None;
    }
    load_devices(&ctx.paths).into_iter().find(|d| ct_eq(d.token.as_bytes(), token.as_bytes()))
}

/// The folder of session `key` (`ID@CREATED`: a number since given to a newer session doesn't
/// count), as the file browser shows it.
fn session_folder(paths: &Paths, key: &str) -> Result<PathBuf, &'static str> {
    let (id, created) = key.split_once('@').ok_or("This session isn't known.")?;
    let reply = client::request(paths, proto::LIST, "").map_err(|_| "rt isn't running on the Mac anymore.")?;
    let f = reply
        .lines()
        .filter_map(|l| l.strip_prefix("session\t"))
        .map(|l| l.split('\t').collect::<Vec<_>>())
        .find(|f| f.first() == Some(&id) && f.get(9) == Some(&created))
        .ok_or("This session ended.")?;
    let claude_cwd = f.get(8).and_then(|j| json::parse(j).ok()).map(|c| c.str_of("cwd").to_string()).unwrap_or_default();
    let shell = f.get(11).and_then(|p| p.parse::<i32>().ok()).filter(|&p| p > 0);
    let home = std::env::var("HOME").unwrap_or_default();
    files::session_root(shell, &claude_cwd, f.get(5).copied().unwrap_or(""), &home).ok_or("This session's folder is gone.")
}

/// `GET /files/ID@CREATED/PATH`: a folder of the session (JSON: `path` as shown, `total`, and
/// `entries` of `{name, dir, size, mtime}`), and `GET /file/ID@CREATED/PATH`: a file of it.
/// PATH is percent-encoded and relative to the session's folder. A paired device's token is
/// required, as for `/alerts`; errors are one plain sentence for the app to show.
fn files_request(ctx: &Ctx, w: &mut TcpStream, req: &ws::Request, peer: SocketAddr, rest: &str, download: bool) -> io::Result<()> {
    let Some(device) = device_of(ctx, req) else {
        log!("refused files for {peer}: unknown device token");
        return ws::respond(w, 401, "Unauthorized", "text/plain", &[], b"not paired\n");
    };
    let no_store = ("Cache-Control", "no-store");
    let fail = |w: &mut TcpStream, msg: &str| ws::respond(w, 404, "Not Found", "text/plain; charset=utf-8", &[no_store], format!("{msg}\n").as_bytes());
    let (key, rel) = rest.split_once('/').unwrap_or((rest, ""));
    let Some(rel) = files::percent_decode(rel) else { return fail(w, "That name isn't valid.") };
    let root = match session_folder(&ctx.paths, key) {
        Ok(r) => r,
        Err(msg) => return fail(w, msg),
    };
    let path = match files::resolve(&root, &rel) {
        Ok(p) => p,
        Err(msg) => return fail(w, msg),
    };
    let home = std::env::var("HOME").unwrap_or_default();
    let shown = files::shown(&path, &home);
    if !download {
        if !path.is_dir() {
            return fail(w, "That's a file, not a folder.");
        }
        let (entries, total) = match files::list(&path, &root) {
            Ok(v) => v,
            Err(e) => return fail(w, &format!("This folder can't be read on the Mac: {e}")),
        };
        let items: Vec<String> = entries
            .iter()
            .map(|e| format!(r#"{{"name":{},"dir":{},"size":{},"mtime":{}}}"#, json_str(&e.name), e.dir, e.size, e.mtime))
            .collect();
        let body = format!(r#"{{"path":{},"total":{total},"entries":[{}]}}"#, json_str(&shown), items.join(","));
        return ws::respond(w, 200, "OK", "application/json", &[no_store], body.as_bytes());
    }
    let (file, len) = match files::open(&path) {
        Ok(v) => v,
        Err(msg) => return fail(w, msg),
    };
    log!("device '{}' downloads {shown} ({} KB)", device.name, len / 1024);
    audit(&ctx.paths, &device.name, key.split('@').next().unwrap_or("-"), "file", &shown);
    // Never shown by a browser on this origin (an .html from the project could read the page's token).
    let headers = [no_store, ("Content-Disposition", "attachment"), ("Content-Security-Policy", "sandbox")];
    ws::respond_file(w, "application/octet-stream", &headers, file, len)
}

/// One line per action taken from a device, in `~/.rt/audit.log` (private).
fn audit(paths: &Paths, device: &str, session: &str, action: &str, detail: &str) {
    let line = format!("{}\t{}\t{}\t{}\t{}\n", local_time(now(), "%Y-%m-%d %H:%M:%S"), device, session, action, claude::snippet(detail, 300));
    let file = OpenOptions::new().create(true).append(true).mode(0o600).open(paths.audit_log());
    if let Ok(mut f) = file {
        let _ = f.write_all(line.as_bytes());
    }
}

fn handle(ctx: &Arc<Ctx>, stream: TcpStream, peer: SocketAddr) -> io::Result<()> {
    stream.set_read_timeout(Some(REQUEST_TIMEOUT))?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let _ = stream.set_nodelay(true);
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut w = stream;
    let req = ws::read_request(&mut reader)?;
    let host = req.header("host").unwrap_or("").to_string();
    if !host_allowed(&host) {
        log!("refused {peer}: unexpected host name {host:?}");
        return ws::respond(&mut w, 421, "Misdirected Request", "text/plain", &[], b"unknown host name\n");
    }
    if req.method != "GET" {
        return ws::respond(&mut w, 405, "Method Not Allowed", "text/plain", &[], b"method not allowed\n");
    }
    if req.path == "/ws" {
        // Browsers always send Origin on WebSocket upgrades: it must be our own page.
        let origin_ok = req.header("origin").is_some_and(|o| o.eq_ignore_ascii_case(&format!("http://{host}")));
        if !origin_ok {
            log!("refused websocket from {peer}: origin {:?}", req.header("origin").unwrap_or(""));
            return ws::respond(&mut w, 403, "Forbidden", "text/plain", &[], b"forbidden origin\n");
        }
        if let Err(e) = ws::accept_upgrade(&mut w, &req) {
            return ws::respond(&mut w, 400, "Bad Request", "text/plain", &[], format!("{e}\n").as_bytes());
        }
        return websocket(ctx, reader, w, peer);
    }
    if req.path == "/alerts" || req.path.starts_with("/alerts/") {
        return alerts_request(ctx, &mut w, &req, peer);
    }
    if let Some(rest) = req.path.strip_prefix("/files/") {
        return files_request(ctx, &mut w, &req, peer, rest, false);
    }
    if let Some(rest) = req.path.strip_prefix("/file/") {
        return files_request(ctx, &mut w, &req, peer, rest, true);
    }
    // Pairing link from the QR code: /P/CODE → the page, with the code in the #fragment (never
    // sent to the server again, and removed from the address bar by the page).
    if let Some(code) = req.path.strip_prefix("/P/").or_else(|| req.path.strip_prefix("/p/")) {
        let code = normalize_code(code);
        if !code.is_empty() && code.len() <= 16 {
            let location = format!("/#pair={code}");
            return ws::respond(&mut w, 302, "Found", "text/plain", &[("Location", &location)], b"");
        }
    }
    match asset(&req.path) {
        Some((content_type, body)) => {
            // `blob:` images: a photo picked on the phone is shrunk on a canvas before sending.
            let csp = format!(
                "default-src 'self'; connect-src 'self' ws://{host}; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; \
                 frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
            );
            // `no-cache` + ETag: the browser keeps its copy and asks each time whether it changed,
            // so an unchanged page costs a 304 instead of 630 KB (and a new rt is picked up at once).
            let etag = etag(&body);
            let headers = [("Content-Security-Policy", csp.as_str()), ("X-Frame-Options", "DENY"), ("ETag", etag.as_str())];
            if req.header("if-none-match").is_some_and(|v| etag_matches(v, &etag)) {
                return ws::respond_not_modified(&mut w, &headers);
            }
            ws::respond(&mut w, 200, "OK", content_type, &headers, &body)
        }
        None => ws::respond(&mut w, 404, "Not Found", "text/plain", &[], b"not found\n"),
    }
}

/// Strong validator of a file's content (FNV-1a, 64 bits: a change detector, not a security check).
fn etag(body: &[u8]) -> String {
    let hash = body.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("\"{hash:016x}\"")
}

/// `If-None-Match`: a list of tags (weak ones too, for a GET) or `*`.
fn etag_matches(header: &str, etag: &str) -> bool {
    header.split(',').map(|t| t.trim()).any(|t| t == "*" || t.strip_prefix("W/").unwrap_or(t) == etag)
}

/// The page's files, built into the binary. `RT_WEB_DIR` serves them from disk instead
/// (handy while working on the page).
fn asset(path: &str) -> Option<(&'static str, Cow<'static, [u8]>)> {
    const JS: &str = "text/javascript; charset=utf-8";
    const CSS: &str = "text/css; charset=utf-8";
    let (name, content_type, embedded): (&str, &str, &'static [u8]) = match path {
        "/" | "/index.html" => ("index.html", "text/html; charset=utf-8", include_bytes!("../web/index.html")),
        "/compat.js" => ("compat.js", JS, include_bytes!("../web/compat.js")),
        "/app.js" => ("app.js", JS, include_bytes!("../web/app.js")),
        "/agent.js" => ("agent.js", JS, include_bytes!("../web/agent.js")),
        "/app.css" => ("app.css", CSS, include_bytes!("../web/app.css")),
        "/icon.svg" => ("icon.svg", "image/svg+xml", include_bytes!("../web/icon.svg")),
        "/manifest.webmanifest" => ("manifest.webmanifest", "application/manifest+json", include_bytes!("../web/manifest.webmanifest")),
        // LEGACY(ios12): lowered to Safari 12 syntax (vendor/downlevel.sh); the as-published files sit
        // next to them for review.
        "/xterm.js" => ("vendor/safari12/xterm.js", JS, include_bytes!("../web/vendor/safari12/xterm.js")),
        "/xterm.css" => ("vendor/xterm.css", CSS, include_bytes!("../web/vendor/xterm.css")),
        "/addon-fit.js" => ("vendor/safari12/addon-fit.js", JS, include_bytes!("../web/vendor/safari12/addon-fit.js")),
        _ => return None,
    };
    if let Some(dir) = std::env::var_os("RT_WEB_DIR") {
        return fs::read(Path::new(&dir).join(name)).ok().map(|b| (content_type, Cow::Owned(b)));
    }
    Some((content_type, Cow::Borrowed(embedded)))
}

// ---------------------------------------------------------------------------------------------
// One WebSocket connection = one page. Text frames from the page are commands
// (`auth TOKEN`, `pair CODE NAME`, `list`, `attach ID ROWS COLS`, `new ROWS COLS`,
// `resize ROWS COLS`, `detach`); binary frames are keyboard input. The server answers with
// JSON text frames and forwards the session's output as binary frames.

struct Attached {
    sock: UnixStream,
}

struct Conn {
    ctx: Arc<Ctx>,
    id: u64,
    peer: SocketAddr,
    out: Arc<Mutex<TcpStream>>,
    /// Bumped on every attach/detach; output from an older attachment is dropped.
    generation: Arc<AtomicU64>,
    attached: Option<Attached>,
    device: Option<String>,
    /// False once the connection is closing (stops its helper threads).
    alive: Arc<AtomicBool>,
    /// The transcript shown in the page's Agent tab. Agent messages are sent while holding this
    /// lock, so a reset and the updates that follow it reach the page in order.
    view: Arc<Mutex<Option<agent::View>>>,
}

fn websocket(ctx: &Arc<Ctx>, mut reader: BufReader<TcpStream>, w: TcpStream, peer: SocketAddr) -> io::Result<()> {
    reader.get_ref().set_read_timeout(Some(AUTH_TIMEOUT))?;
    let out = Arc::new(Mutex::new(w));
    let alive = Arc::new(AtomicBool::new(true));
    {
        let (out, alive) = (out.clone(), alive.clone());
        thread::spawn(move || {
            while alive.load(Ordering::SeqCst) {
                thread::sleep(PING_EVERY);
                if !alive.load(Ordering::SeqCst) || ws::write_frame(&mut *lock(&out), ws::OP_PING, b"").is_err() {
                    break;
                }
            }
        });
    }
    let mut c = Conn {
        ctx: ctx.clone(),
        id: ctx.next_conn.fetch_add(1, Ordering::SeqCst),
        peer,
        out: out.clone(),
        generation: Arc::new(AtomicU64::new(0)),
        attached: None,
        device: None,
        alive: alive.clone(),
        view: Arc::new(Mutex::new(None)),
    };
    let result = c.run(&mut reader);
    alive.store(false, Ordering::SeqCst);
    c.detach();
    if lock(&ctx.devices_online).remove(&c.id).is_some() {
        ctx.write_state();
        log!("device '{}' disconnected", c.device.as_deref().unwrap_or("?"));
    }
    let _ = lock(&out).shutdown(Shutdown::Both);
    result
}

impl Conn {
    fn send(&self, json: &str) -> io::Result<()> {
        ws::write_text(&mut *lock(&self.out), json)
    }

    fn send_error(&self, msg: &str) -> io::Result<()> {
        self.send(&format!(r#"{{"t":"error","msg":{}}}"#, json_str(msg)))
    }

    fn run(&mut self, r: &mut BufReader<TcpStream>) -> io::Result<()> {
        let mut frames = ws::Reader::default();
        loop {
            let max = if self.device.is_some() { MAX_DEVICE_MESSAGE } else { MAX_MESSAGE };
            match frames.read(r, max)? {
                Message::Close => {
                    let _ = ws::write_frame(&mut *lock(&self.out), ws::OP_CLOSE, &[]);
                    return Ok(());
                }
                Message::Ping(p) => ws::write_frame(&mut *lock(&self.out), ws::OP_PONG, &p)?,
                Message::Binary(data) => {
                    if let (Some(_), Some(a)) = (&self.device, &mut self.attached) {
                        let _ = proto::write_frame(&mut a.sock, proto::INPUT, &data);
                    }
                }
                Message::Text(line) => self.command(r, &line)?,
            }
        }
    }

    fn command(&mut self, r: &BufReader<TcpStream>, line: &str) -> io::Result<()> {
        let mut words = line.split(' ');
        let cmd = words.next().unwrap_or("");
        if self.device.is_none() {
            return match cmd {
                "auth" => self.auth(r, words.next().unwrap_or("")),
                "pair" => {
                    let code = words.next().unwrap_or("").to_string();
                    let name = words.collect::<Vec<_>>().join(" ");
                    self.pair(r, &code, &name)
                }
                _ => self.send(r#"{"t":"denied","reason":"This device is not paired."}"#),
            };
        }
        let mut num = || words.next().and_then(|v| v.parse::<u16>().ok()).unwrap_or(0);
        match cmd {
            "list" => {
                let json = self.sessions_json();
                self.send(&json)
            }
            "attach" => {
                let target = num().to_string();
                let (rows, cols) = (num(), num());
                self.attach(false, &target, rows, cols)
            }
            "new" => {
                let (rows, cols) = (num(), num());
                self.attach(true, "", rows, cols)
            }
            "resize" => {
                let (rows, cols) = (num(), num());
                if let Some(a) = &mut self.attached {
                    let _ = proto::write_frame(&mut a.sock, proto::RESIZE, &proto::resize_payload(rows, cols));
                }
                Ok(())
            }
            "detach" => {
                self.detach();
                Ok(())
            }
            // Acting on a session without opening its terminal (agent page).
            "answer" => {
                // `answer ID SIG KEYS [TEXT…]`: KEYS is "esc", one option, or the options to tick
                // in a multi-select question ("1,3"); TEXT goes in its "Type something" option.
                let rest = line.splitn(5, ' ').collect::<Vec<_>>();
                let arg = |i: usize| rest.get(i).copied().unwrap_or("").to_string();
                self.answer(&arg(1), &arg(2), &arg(3), &arg(4))
            }
            "say" => {
                // `say ID TEXT…`: the text keeps its spaces and newlines.
                let rest = line.splitn(3, ' ').collect::<Vec<_>>();
                let (id, text) = (rest.get(1).copied().unwrap_or(""), rest.get(2).copied().unwrap_or(""));
                self.say(id, text)
            }
            "stop" => {
                let id = words.next().unwrap_or("").to_string();
                self.keys(&id, b"\x1b", "stop", r#"{"t":"stopped"}"#)
            }
            "mode" => {
                let id = words.next().unwrap_or("").to_string();
                self.keys(&id, b"\x1b[Z", "mode", r#"{"t":"mode_changed"}"#)
            }
            // `kill ID CREATED`: ends the session the page showed, never one that got its number since.
            "kill" => {
                let id = words.next().unwrap_or("").to_string();
                let created = words.next().unwrap_or("").to_string();
                self.kill(&id, &created)
            }
            // `order KEY…` (ID@CREATED): the list as arranged on a device, shared by all of them;
            // no key goes back to the order by status.
            "order" => {
                let keys: Vec<&str> = words.filter(|k| is_session_key(k)).take(MAX_ORDER).collect();
                self.save_order(&keys)
            }
            // Agent tab: a Claude session's transcript as a timeline.
            "agent" => {
                let id = words.next().unwrap_or("").to_string();
                self.agent_open(&id)
            }
            "agent_more" => self.agent_with(|v| v.more().map(Some)),
            "agent_close" => {
                *lock(&self.view) = None;
                Ok(())
            }
            "step" => {
                let tool = words.next().unwrap_or("").to_string();
                self.agent_with(|v| Ok(Some(v.step(&tool).unwrap_or_else(|| r#"{"t":"error","msg":"These details are no longer available."}"#.into()))))
            }
            "history" => {
                let id = words.next().unwrap_or("").to_string();
                match self.transcript_of(&id) {
                    Ok((path, _)) => self.send(&agent::history_json(&id, &path)),
                    Err(msg) => self.send_error(&msg),
                }
            }
            "past" => {
                let id = words.next().unwrap_or("").to_string();
                let name = words.next().unwrap_or("").to_string();
                self.past_open(&id, &name)
            }
            // A photo for Claude: saved on the Mac, its path goes into the message.
            "upload" => {
                let id = words.next().unwrap_or("").to_string();
                let data = words.next().unwrap_or("").to_string();
                self.upload(&id, &data)
            }
            // Slash-command picker: the skills this session's Claude offers.
            "commands" => {
                let id = words.next().unwrap_or("").to_string();
                let home = std::env::var("HOME").unwrap_or_default();
                let transcript = session_claude(&self.ctx.paths, &id).map(|c| c.str_of("transcript").to_string()).unwrap_or_default();
                self.send(&agent::skills_json(&id, Path::new(&transcript), &home))
            }
            // The auto-off time: `time add SECS` (from now if there is none), `time none`.
            "time" => match (words.next(), words.next().and_then(|v| v.parse::<u64>().ok())) {
                (Some("add"), Some(secs)) if (60..=MAX_TIME_ADD).contains(&secs) => self.set_time(Some(secs)),
                (Some("none"), _) => self.set_time(None),
                _ => self.send_error("Usage: time add SECS (60 to 86400) | time none"),
            },
            _ => self.send_error(&format!("unknown command '{cmd}'")),
        }
    }

    fn auth(&mut self, r: &BufReader<TcpStream>, token: &str) -> io::Result<()> {
        let device = load_devices(&self.ctx.paths).into_iter().find(|d| !token.is_empty() && ct_eq(d.token.as_bytes(), token.as_bytes()));
        match device {
            Some(d) => self.authenticated(r, d.token, d.name),
            None => {
                log!("refused {}: unknown device token", self.peer);
                self.send(r#"{"t":"denied","reason":"This device is no longer paired. Pair it again."}"#)
            }
        }
    }

    fn pair(&mut self, r: &BufReader<TcpStream>, code: &str, name: &str) -> io::Result<()> {
        let paths = self.ctx.paths.clone();
        let token = {
            let mut fails = lock(&self.ctx.pair_failures);
            let Some(expected) = current_pairing(&paths) else {
                return self.send(r#"{"t":"denied","reason":"No pairing code is active. On the Mac, run: rt remote pair"}"#);
            };
            if fails.0 != expected {
                *fails = (expected.clone(), 0);
            }
            if !ct_eq(normalize_code(code).as_bytes(), expected.as_bytes()) {
                fails.1 += 1;
                log!("wrong pairing code from {} ({}/{PAIR_MAX_FAILURES})", self.peer, fails.1);
                if fails.1 >= PAIR_MAX_FAILURES {
                    remove_if_exists(&paths.remote_pair());
                    log!("pairing code cancelled after {PAIR_MAX_FAILURES} wrong attempts");
                    return self.send(r#"{"t":"denied","reason":"Too many wrong codes: this code is cancelled. On the Mac, run: rt remote pair"}"#);
                }
                return self.send(r#"{"t":"denied","reason":"Wrong pairing code."}"#);
            }
            remove_if_exists(&paths.remote_pair()); // one device per code
            let token = new_token()?;
            let mut devices = load_devices(&paths);
            let name: String = name.chars().filter(|c| !c.is_control()).take(40).collect();
            let name = if name.trim().is_empty() { "Browser".to_string() } else { name.trim().to_string() };
            devices.push(Device { token: token.clone(), created: now(), name: name.clone() });
            save_devices(&paths, &devices)?;
            log!("paired device '{name}' from {}", self.peer);
            (token, name)
        };
        self.send(&format!(r#"{{"t":"paired","token":{}}}"#, json_str(&token.0)))?;
        self.authenticated(r, token.0, token.1)
    }

    fn authenticated(&mut self, r: &BufReader<TcpStream>, token: String, name: String) -> io::Result<()> {
        r.get_ref().set_read_timeout(Some(IDLE_TIMEOUT))?;
        let handle = lock(&self.out).try_clone()?;
        lock(&self.ctx.devices_online).insert(self.id, (token, handle));
        self.ctx.write_state();
        log!("device '{name}' connected from {}", self.peer);
        let host = bonjour_name().unwrap_or_default();
        let addrs: Vec<String> = mac_addresses(self.ctx.port).iter().map(|a| json_str(a)).collect();
        self.send(&format!(
            r#"{{"t":"ready","device":{},"host":{},"now":{},"addrs":[{}]}}"#,
            json_str(&name),
            json_str(host.trim_end_matches(".local")),
            now(),
            addrs.join(",")
        ))?;
        self.device = Some(name);
        // Push the session list (with Claude states) whenever it changes, so the page shows
        // "needs you" within a second without polling.
        let (ctx, out, alive, view) = (self.ctx.clone(), self.out.clone(), self.alive.clone(), self.view.clone());
        thread::spawn(move || watch_agent(ctx, out, alive, view));
        // Alerts made from now on follow the list they come from.
        let (ctx, out, alive) = (self.ctx.clone(), self.out.clone(), self.alive.clone());
        thread::spawn(move || {
            let mut last = String::new();
            let mut seen = lock(&ctx.alerts).last_id();
            while alive.load(Ordering::SeqCst) {
                let json = sessions_json(&ctx.paths);
                if json != last {
                    if ws::write_text(&mut *lock(&out), &json).is_err() {
                        break;
                    }
                    last = json;
                }
                let new = lock(&ctx.alerts).after(seen);
                for a in new {
                    seen = a.id;
                    if ws::write_text(&mut *lock(&out), &format!(r#"{{"t":"alert",{}"#, &a.to_json()[1..])).is_err() {
                        return;
                    }
                }
                thread::sleep(PUSH_EVERY);
            }
        });
        Ok(())
    }

    fn sessions_json(&self) -> String {
        sessions_json(&self.ctx.paths)
    }

    /// The current transcript of session `id` and Claude's folder, if a device may read it.
    fn transcript_of(&self, id: &str) -> Result<(PathBuf, String), String> {
        let home = std::env::var("HOME").unwrap_or_default();
        let c = session_claude(&self.ctx.paths, id).ok_or("Claude isn't running in this session.")?;
        let path = agent::allowed(Path::new(c.str_of("transcript")), &home).ok_or("No conversation to show for this session yet.")?;
        Ok((path, c.str_of("cwd").to_string()))
    }

    /// The Agent tab couldn't open a conversation (its own message type: the page shows it in
    /// the tab rather than as a terminal error).
    fn agent_error(&self, id: &str, msg: &str) -> io::Result<()> {
        self.send(&format!(r#"{{"t":"agent_error","id":{},"msg":{}}}"#, json_str(id), json_str(msg)))
    }

    fn agent_open(&mut self, id: &str) -> io::Result<()> {
        let home = std::env::var("HOME").unwrap_or_default();
        let (path, cwd) = match self.transcript_of(id) {
            Ok(v) => v,
            Err(msg) => return self.agent_error(id, &msg),
        };
        let mut view = lock(&self.view);
        match agent::View::open(id, path, &cwd, &home, false, agent::CHUNK) {
            Ok(mut v) => {
                let msg = v.full_json();
                *view = Some(v);
                self.send(&msg)
            }
            Err(e) => {
                *view = None;
                self.agent_error(id, &format!("Can't read the conversation: {e}"))
            }
        }
    }

    fn past_open(&mut self, id: &str, name: &str) -> io::Result<()> {
        let home = std::env::var("HOME").unwrap_or_default();
        let (current, cwd) = match self.transcript_of(id) {
            Ok(v) => v,
            Err(msg) => return self.send_error(&msg),
        };
        let Some(path) = agent::past_path(&current, name).and_then(|p| agent::allowed(&p, &home)) else {
            return self.send_error("That conversation isn't available.");
        };
        let mut view = lock(&self.view);
        match agent::View::open(id, path, &cwd, &home, true, agent::CHUNK) {
            Ok(mut v) => {
                let msg = v.full_json();
                *view = Some(v);
                self.send(&msg)
            }
            Err(e) => self.send_error(&format!("Can't read the conversation: {e}")),
        }
    }

    /// Run `f` on the open view and send what it returns.
    fn agent_with(&mut self, f: impl FnOnce(&mut agent::View) -> io::Result<Option<String>>) -> io::Result<()> {
        let mut view = lock(&self.view);
        let Some(v) = view.as_mut() else { return self.send_error("No conversation is open.") };
        match f(v) {
            Ok(Some(msg)) => self.send(&msg),
            Ok(None) => Ok(()),
            Err(e) => self.send_error(&format!("Can't read the conversation: {e}")),
        }
    }

    fn audit(&self, session: &str, action: &str, detail: &str) {
        audit(&self.ctx.paths, self.device.as_deref().unwrap_or("?"), session, action, detail);
    }

    fn type_into(&self, id: &str, data: &[u8]) -> io::Result<()> {
        client::request_raw(&self.ctx.paths, proto::SEND, &proto::send_request(id, data)).map(|_| ())
    }

    /// Answer Claude's menu: only if the menu on screen is still the one the device saw.
    fn answer(&mut self, id: &str, sig: &str, keys: &str, text: &str) -> io::Result<()> {
        let Some(menu) = self.menu_of(id) else {
            return self.send_error("Claude isn't asking anything right now.");
        };
        if menu.sig != sig {
            return self.send_error("This question changed on the Mac: look again.");
        }
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let keys: Vec<&str> = keys.split(',').filter(|k| !k.is_empty()).collect();
        let done = match keys.as_slice() {
            ["esc"] => self.type_into(id, b"\x1b").map(|()| "Esc".to_string()).map_err(|e| e.to_string()),
            [] => Err("Pick an option first.".to_string()),
            _ if keys.iter().any(|k| menu.label(k).is_none()) => Err("That option isn't in the menu.".to_string()),
            _ if menu.multi() && keys.iter().all(|k| menu.ticked(k).is_some()) => self.tick_and_submit(id, &menu, &keys, &text),
            [key] => self.choose(id, &menu, key, &text),
            _ => Err("Pick only one option.".to_string()),
        };
        match done {
            Ok(label) => {
                self.audit(id, "answer", &label);
                self.send(&format!(r#"{{"t":"answered","id":{},"label":{}}}"#, json_str(id), json_str(&label)))
            }
            Err(e) => self.send_error(&e),
        }
    }

    fn menu_of(&self, id: &str) -> Option<claude::Menu> {
        claude::choice_menu(&client::request(&self.ctx.paths, proto::SCREEN, id).unwrap_or_default())
    }

    fn key(&self, id: &str, data: &[u8], pause_ms: u64) -> Result<(), String> {
        self.type_into(id, data).map_err(|e| e.to_string())?;
        thread::sleep(Duration::from_millis(pause_ms));
        Ok(())
    }

    /// One option: its digit answers. The digit of "Type something" only puts the cursor in it:
    /// your words follow, then Enter.
    fn choose(&self, id: &str, menu: &claude::Menu, key: &str, text: &str) -> Result<String, String> {
        let label = format!("{key}. {}", menu.label(key).unwrap_or_default());
        if menu.free.as_deref() != Some(key) || text.is_empty() {
            self.key(id, key.as_bytes(), 0)?;
            return Ok(label);
        }
        self.key(id, key.as_bytes(), 200)?;
        if self.menu_of(id).map(|m| m.cursor) != menu.row(key) {
            return Err("Claude didn't open the text field: finish the answer on the Mac.".into());
        }
        self.key(id, text.as_bytes(), 150)?;
        self.key(id, b"\r", 0)?;
        Ok(format!("{key}. {text}"))
    }

    /// A multi-select question: tick and untick to match `keys` (a digit doesn't move the
    /// cursor), write your words in "Type something" with the cursor on it, then Enter on Submit.
    fn tick_and_submit(&self, id: &str, menu: &claude::Menu, keys: &[&str], text: &str) -> Result<String, String> {
        let words = menu.free.as_deref().filter(|f| keys.contains(f) && !text.is_empty());
        for ((key, _), ticked) in menu.options.iter().zip(&menu.boxes) {
            let Some(ticked) = *ticked else { continue };
            if Some(key.as_str()) != words && keys.contains(&key.as_str()) != ticked {
                self.key(id, key.as_bytes(), 80)?;
            }
        }
        if let Some(free) = words {
            self.move_cursor(id, |m| m.row(free))?;
            self.key(id, text.as_bytes(), 150)?;
        }
        self.move_cursor(id, |m| m.submit)?;
        self.key(id, b"\r", 0)?;
        let labels: Vec<&str> = keys.iter().map(|k| if Some(*k) == words { text } else { menu.label(k).unwrap_or_default() }).collect();
        Ok(labels.join(" · "))
    }

    /// Move Claude's cursor with arrow keys to the row `target` names in the menu on screen,
    /// reading the screen again after each try.
    fn move_cursor(&self, id: &str, target: impl Fn(&claude::Menu) -> Option<usize>) -> Result<(), String> {
        for _ in 0..3 {
            let m = self.menu_of(id).ok_or("The question closed on the Mac.")?;
            let to = target(&m).ok_or("The question changed on the Mac: finish it there.")?;
            if m.cursor == to {
                return Ok(());
            }
            let (arrow, n) = if to > m.cursor { (b"\x1b[B", to - m.cursor) } else { (b"\x1b[A", m.cursor - to) };
            for _ in 0..n {
                self.key(id, arrow, 60)?;
            }
            thread::sleep(Duration::from_millis(150));
        }
        Err("Couldn't move Claude's cursor: finish the answer on the Mac.".into())
    }

    /// Type a message as the user: text first (bracketed paste if it has several lines), then
    /// Enter as a separate keystroke, as Claude Code expects.
    fn say(&mut self, id: &str, text: &str) -> io::Result<()> {
        let text = text.replace("\r\n", "\n");
        if text.trim().is_empty() {
            return self.send_error("Nothing to send.");
        }
        let body = if text.contains('\n') { format!("\x1b[200~{text}\x1b[201~") } else { text.clone() };
        if let Err(e) = self.type_into(id, body.as_bytes()) {
            return self.send_error(&e.to_string());
        }
        thread::sleep(Duration::from_millis(150));
        if let Err(e) = self.type_into(id, b"\r") {
            return self.send_error(&e.to_string());
        }
        self.audit(id, "say", &text);
        self.send(&format!(r#"{{"t":"said","id":{},"at":{}}}"#, json_str(id), now()))
    }

    fn upload(&mut self, session: &str, b64: &str) -> io::Result<()> {
        let Some(bytes) = ws::base64_decode(b64) else { return self.send_error("That photo didn't arrive whole: try again.") };
        let tag: String = random_bytes(3)?.iter().map(|b| format!("{b:02x}")).collect();
        let stem = format!("{}-{tag}", local_time(now(), "%Y%m%d-%H%M%S"));
        match agent::save_upload(&self.ctx.paths.uploads(), &bytes, &stem) {
            Ok(path) => {
                let home = std::env::var("HOME").unwrap_or_default();
                let full = path.to_string_lossy().into_owned();
                let shown = match full.strip_prefix(&home) {
                    Some(rest) if !home.is_empty() && rest.starts_with('/') => format!("~{rest}"),
                    _ => full,
                };
                log!("device '{}' sent a photo ({} KB)", self.device.as_deref().unwrap_or("?"), bytes.len() / 1024);
                self.audit(session, "photo", &shown);
                self.send(&format!(r#"{{"t":"uploaded","id":{},"path":{},"bytes":{}}}"#, json_str(session), json_str(&shown), bytes.len()))
            }
            Err(msg) => self.send_error(&msg),
        }
    }

    /// Push the auto-off time back by `add` seconds, or remove it (`None`).
    fn set_time(&mut self, add: Option<u64>) -> io::Result<()> {
        let paths = &self.ctx.paths;
        let until = match add {
            Some(secs) => {
                let t = read_until(paths).unwrap_or(0).max(now()) + secs;
                write_private(&paths.remote_until(), &format!("{t}\n"))?;
                Some(t)
            }
            None => {
                remove_if_exists(&paths.remote_until());
                None
            }
        };
        let detail = until.map(|t| format!("until {}", until_text(t, now()))).unwrap_or_else(|| "no time limit".into());
        log!("device '{}' changed the time limit: {detail}", self.device.as_deref().unwrap_or("?"));
        self.audit("-", "remote-time", &detail);
        self.send(&format!(r#"{{"t":"time","until":{}}}"#, until.map(|t| t.to_string()).unwrap_or_else(|| "null".into())))
    }

    fn keys(&mut self, id: &str, data: &[u8], action: &str, reply: &str) -> io::Result<()> {
        match self.type_into(id, data) {
            Ok(()) => {
                self.audit(id, action, "");
                self.send(reply)
            }
            Err(e) => self.send_error(&e.to_string()),
        }
    }

    fn kill(&mut self, id: &str, created: &str) -> io::Result<()> {
        let reply = client::request(&self.ctx.paths, proto::LIST, "").unwrap_or_default();
        let sessions: Vec<Vec<&str>> = reply.lines().filter_map(|l| l.strip_prefix("session\t")).map(|l| l.split('\t').collect()).collect();
        let Some(s) = sessions.iter().find(|f| !id.is_empty() && f.first() == Some(&id)) else {
            return self.send_error("This session already ended.");
        };
        if s.get(9) != Some(&created) {
            return self.send_error("This session changed on the Mac: look again.");
        }
        // The daemon also takes names: a session named like this number would be the one ended.
        if sessions.iter().any(|f| f.get(1) == Some(&id) && f.first() != Some(&id)) {
            return self.send_error("Another session is named like this number: end this one on the Mac (rt kill).");
        }
        match client::request(&self.ctx.paths, proto::KILL, id) {
            Ok(_) => {
                self.audit(id, "kill", "");
                self.send(&format!(r#"{{"t":"killed","id":{id}}}"#))
            }
            Err(e) => self.send_error(&e.to_string()),
        }
    }

    /// Every page gets the new order with its next session list (within PUSH_EVERY).
    fn save_order(&mut self, keys: &[&str]) -> io::Result<()> {
        let path = self.ctx.paths.remote_order();
        let tmp = path.with_extension("order.tmp");
        let body: String = keys.iter().map(|k| format!("{k}\n")).collect();
        match fs::write(&tmp, body).and_then(|_| fs::rename(&tmp, &path)) {
            Ok(()) => Ok(()),
            Err(e) => {
                log!("cannot write {}: {e}", path.display());
                self.send_error("The order couldn't be saved on the Mac.")
            }
        }
    }

    fn attach(&mut self, create: bool, target: &str, rows: u16, cols: u16) -> io::Result<()> {
        self.detach();
        let paths = &self.ctx.paths;
        let attached = (|| -> io::Result<(UnixStream, u32, String)> {
            let mut sock = if create {
                client::connect_or_start(paths, &self.ctx.exe)?
            } else {
                client::connect(paths).map_err(|_| other("no sessions (rt is not running on the Mac)"))?
            };
            let req = AttachReq {
                create,
                kind: ClientKind::Remote,
                rows,
                cols,
                target: target.to_string(),
                name: String::new(),
                cwd: std::env::var("HOME").unwrap_or_default(),
                shell: pty::default_shell(),
                env: web_env(),
            };
            proto::write_frame(&mut sock, proto::ATTACH, &req.encode())?;
            let (ty, p) = proto::read_frame(&mut sock)?;
            if ty != proto::ATTACHED {
                return Err(other(String::from_utf8_lossy(&p)));
            }
            let mut d = Dec::new(&p);
            Ok((sock, d.u32()?, d.str()?))
        })();
        let (sock, id, name) = match attached {
            Ok(v) => v,
            Err(e) => return self.send_error(&e.to_string()),
        };
        let reader = sock.try_clone()?;
        let mine = {
            let mut w = lock(&self.out);
            let mine = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
            ws::write_text(&mut *w, &format!(r#"{{"t":"attached","id":{id},"name":{}}}"#, json_str(&name)))?;
            mine
        };
        log!("device '{}' attached to session {id}", self.device.as_deref().unwrap_or("?"));
        let (out, generation) = (self.out.clone(), self.generation.clone());
        thread::spawn(move || forward(reader, out, generation, mine, id));
        self.attached = Some(Attached { sock });
        Ok(())
    }

    fn detach(&mut self) {
        if let Some(mut a) = self.attached.take() {
            {
                let _w = lock(&self.out);
                self.generation.fetch_add(1, Ordering::SeqCst); // silence its output first
            }
            let _ = proto::write_frame(&mut a.sock, proto::DETACH, &[]);
            let _ = a.sock.shutdown(Shutdown::Both);
        }
    }
}

/// Keep the Agent tab of one connection up to date: new lines of the transcript every second,
/// and the new conversation after `/clear` (the session's transcript path changes).
fn watch_agent(ctx: Arc<Ctx>, out: Arc<Mutex<TcpStream>>, alive: Arc<AtomicBool>, view: Arc<Mutex<Option<agent::View>>>) {
    let home = std::env::var("HOME").unwrap_or_default();
    while alive.load(Ordering::SeqCst) {
        thread::sleep(PUSH_EVERY);
        let mut guard = lock(&view);
        let Some(v) = guard.as_mut() else { continue };
        let mut msg = None;
        if !v.past {
            let now = session_claude(&ctx.paths, &v.session).and_then(|c| agent::allowed(Path::new(c.str_of("transcript")), &home).map(|p| (p, c.str_of("cwd").to_string())));
            if let Some((path, cwd)) = now.filter(|(p, _)| *p != v.path)
                && let Ok(mut nv) = agent::View::open(&v.session, path, &cwd, &home, false, agent::CHUNK)
            {
                msg = Some(nv.full_json());
                *v = nv;
            }
        }
        if msg.is_none() {
            msg = v.poll().unwrap_or(None);
        }
        if let Some(m) = msg
            && ws::write_text(&mut *lock(&out), &m).is_err()
        {
            break;
        }
    }
}

/// Claude's state in session `id` (the JSON object the daemon keeps), if Claude is there.
fn session_claude(paths: &Paths, id: &str) -> Option<json::Value> {
    let reply = client::request(paths, proto::LIST, "").ok()?;
    let fields: Vec<&str> = reply.lines().filter_map(|l| l.strip_prefix("session\t")).map(|l| l.split('\t').collect::<Vec<_>>()).find(|f| f.first() == Some(&id))?;
    json::parse(fields.get(8)?).ok().filter(|c| c.get("state").is_some())
}

/// The session list as the page's JSON `sessions` message. Claude sessions get what their
/// screen shows (the choice menu Claude is waiting on, the permission mode). Times are Unix
/// timestamps (the `ready` message gives the Mac's clock), and the stall time only appears after
/// a minute of silence, so the message only changes when something actually changed. `until`
/// is the auto-off time of remote access (null: no limit).
fn sessions_json(paths: &Paths) -> String {
    let reply = client::request(paths, proto::LIST, "").unwrap_or_default();
    let home = std::env::var("HOME").unwrap_or_default();
    let n = |v: Option<&&str>| v.and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let mac_input = reply.lines().next().and_then(|l| l.split('\t').nth(3)).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let now = now();
    let rows: Vec<Vec<&str>> = reply.lines().filter_map(|l| l.strip_prefix("session\t")).map(|l| l.split('\t').collect()).filter(|f: &Vec<&str>| f.len() >= 7).collect();
    let items: Vec<String> = rows
        .iter()
        .map(|f| {
            let (cols, rows) = f[3].split_once('x').unwrap_or(("0", "0"));
            let cwd = match f[5].strip_prefix(&home) {
                Some(rest) if !home.is_empty() => format!("~{rest}"),
                _ => f[5].to_string(),
            };
            let last_output = n(f.get(10));
            let quiet = if last_output > 0 && now.saturating_sub(last_output) >= 60 { last_output } else { 0 };
            let claude = match f.get(8).copied().filter(|j| j.starts_with('{') && j.ends_with('}')) {
                None => "null".to_string(),
                Some(j) => {
                    let screen = client::request(paths, proto::SCREEN, f[0]).unwrap_or_default();
                    let menu = match claude::choice_menu(&screen).filter(|_| j.contains(r#""state":"needs""#)) {
                        Some(m) => {
                            let opts: Vec<String> = m.options.iter().map(|(k, l)| format!("[{},{}]", json_str(k), json_str(l))).collect();
                            let keys = |f: fn(Option<bool>) -> bool| -> String {
                                m.options.iter().zip(&m.boxes).filter(|(_, b)| f(**b)).map(|((k, _), _)| json_str(k)).collect::<Vec<_>>().join(",")
                            };
                            let free = m.free.as_deref().map(json_str).unwrap_or_else(|| "null".into());
                            format!(
                                r#"{{"sig":{},"options":[{}],"boxes":[{}],"ticked":[{}],"free":{free}}}"#,
                                json_str(&m.sig),
                                opts.join(","),
                                keys(|b| b.is_some()),
                                keys(|b| b == Some(true))
                            )
                        }
                        None => "null".to_string(),
                    };
                    let mode = claude::screen_mode(&screen).map(|m| json_str(&m)).unwrap_or_else(|| "null".into());
                    format!(r#"{},"menu":{menu},"screen_mode":{mode}}}"#, &j[..j.len() - 1])
                }
            };
            format!(
                r#"{{"id":{},"name":{},"windows":{},"remote":{},"cols":{},"rows":{},"running":{},"cwd":{},"created":{},"quiet":{},"claude":{}}}"#,
                n(f.first()),
                json_str(f[1]),
                n(f.get(2)),
                n(f.get(7)),
                n(Some(&cols)),
                n(Some(&rows)),
                json_str(f[4]),
                json_str(&cwd),
                n(f.get(9)),
                quiet,
                claude
            )
        })
        .collect();
    let until = read_until(paths).map(|t| t.to_string()).unwrap_or_else(|| "null".into());
    // The arranged order, without the sessions that ended since.
    let live: Vec<String> = rows.iter().filter_map(|f| f.get(9).map(|created| format!("{}@{created}", f[0]))).collect();
    let saved = fs::read_to_string(paths.remote_order()).unwrap_or_default();
    let order: Vec<String> = saved.lines().filter(|k| live.iter().any(|l| l == k)).map(json_str).collect();
    format!(r#"{{"t":"sessions","mac_input":{mac_input},"until":{until},"order":[{}],"list":[{}]}}"#, order.join(","), items.join(","))
}

/// `ID@CREATED`, the key a page gives a session (numbers are reused, creation times are not).
fn is_session_key(k: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit());
    k.split_once('@').is_some_and(|(id, created)| digits(id) && digits(created))
}

/// Session → page: output as binary frames, size and exit as JSON.
fn forward(mut sock: UnixStream, out: Arc<Mutex<TcpStream>>, generation: Arc<AtomicU64>, mine: u64, id: u32) {
    let mut exited = false;
    while let Ok((ty, data)) = proto::read_frame(&mut sock) {
        let mut w = lock(&out);
        if generation.load(Ordering::SeqCst) != mine {
            return; // the page switched sessions
        }
        let sent = match ty {
            proto::OUTPUT => ws::write_frame(&mut *w, ws::OP_BINARY, &data),
            proto::SIZE => {
                let mut d = Dec::new(&data);
                let (rows, cols) = (d.u16().unwrap_or(0), d.u16().unwrap_or(0));
                ws::write_text(&mut *w, &format!(r#"{{"t":"size","rows":{rows},"cols":{cols}}}"#))
            }
            proto::EXIT => {
                exited = true;
                let code = Dec::new(&data).i32().unwrap_or(0);
                ws::write_text(&mut *w, &format!(r#"{{"t":"exit","id":{id},"code":{code}}}"#))
            }
            _ => Ok(()),
        };
        if sent.is_err() {
            let _ = w.shutdown(Shutdown::Both); // page gone: end the connection
            return;
        }
    }
    let mut w = lock(&out);
    if !exited && generation.load(Ordering::SeqCst) == mine {
        let _ = ws::write_text(&mut *w, &format!(r#"{{"t":"detached","id":{id}}}"#));
    }
}

/// Environment for sessions started from the page: the server's, as a 256-color terminal.
/// No COLORTERM=truecolor: a session outlives the device that started it, and Terminal.app
/// before macOS 26 misreads 24-bit colors when it attaches later.
fn web_env() -> Vec<String> {
    let mut env: Vec<String> = client::current_env()
        .into_iter()
        .filter(|kv| {
            let k = kv.split('=').next().unwrap_or("");
            !matches!(k, "TERM" | "COLORTERM" | "TERM_PROGRAM" | "TERM_PROGRAM_VERSION" | "TERM_SESSION_ID" | "RT_SESSION") && !k.starts_with("ITERM_")
        })
        .collect();
    env.push("TERM=xterm-256color".into());
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etags() {
        let tag = etag(b"hello");
        assert_eq!(tag, "\"a430d84680aabd0b\"", "FNV-1a 64 of 'hello'");
        assert_ne!(etag(b"hello!"), tag);
        assert!(etag_matches(&tag, &tag));
        assert!(etag_matches(&format!("\"x\", W/{tag}"), &tag));
        assert!(etag_matches("*", &tag));
        assert!(!etag_matches("\"a430d84680aabd0c\"", &tag));
    }

    #[test]
    fn host_names() {
        for ok in ["my-mac.local:7681", "My-Mac.local", "192.168.1.20:7681", "localhost:7681", "127.0.0.1", "[::1]:7681"] {
            assert!(host_allowed(ok), "{ok}");
        }
        for bad in ["", "evil.example:7681", "evil.example", "mac.local.evil.example", ".local", "a b.local", "x;y.local"] {
            assert!(!host_allowed(bad), "{bad}");
        }
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("90s"), Some(90));
        assert_eq!(parse_duration("30m"), Some(1800));
        assert_eq!(parse_duration("2h"), Some(7200));
        assert_eq!(parse_duration("1h30m"), Some(5400));
        assert_eq!(parse_duration("45"), Some(2700));
        assert_eq!(parse_duration("0"), None);
        assert_eq!(parse_duration("2x"), None);
        assert_eq!(parse_duration(""), None);
    }

    #[test]
    fn until_texts() {
        let mut now = 1_800_000_000; // a local noon, so +1 h is still today
        while local_time(now, "%H") != "12" {
            now += 3600;
        }
        assert_eq!(until_text(now + 3600, now), local_time(now + 3600, "%H:%M"));
        assert_eq!(until_text(now + 86400, now), format!("tomorrow {}", local_time(now + 86400, "%H:%M")));
        let far = now + 250 * 3600;
        let text = until_text(far, now);
        assert!(text.starts_with(&local_time(far, "%a %b")) && text.ends_with(&local_time(far, " %H:%M")), "{text}");
        assert!(!text.contains("  ") && !text.contains(&local_time(far, "%Y")), "{text}");
        assert!(until_text(now + 400 * 86400, now).contains(&local_time(now + 400 * 86400, " %Y ")));
    }

    #[test]
    fn pairing_codes() {
        let c = new_code().unwrap();
        assert_eq!(c.len(), PAIR_LEN);
        assert!(c.bytes().all(|b| PAIR_ALPHABET.contains(&b)));
        assert_eq!(normalize_code(&format_code(&c).to_lowercase()), c);
        assert!(ct_eq(b"abc", b"abc") && !ct_eq(b"abc", b"abd") && !ct_eq(b"abc", b"ab"));
    }

    #[test]
    fn loopback_is_allowed_and_public_addresses_are_not() {
        assert!(peer_allowed("127.0.0.1".parse().unwrap()));
        assert!(peer_allowed("::1".parse().unwrap()));
        assert!(!peer_allowed("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn qr_renders_compact_and_gapless() {
        let link = pairing_link("http://my-mac.local:7681", "ABCD2345");
        assert_eq!(link, "HTTP://MY-MAC.LOCAL:7681/P/ABCD2345");
        let (q, height) = qr_text(&link).unwrap();
        // Alphanumeric mode keeps this link in a version 2 code (25 modules + 2x2 border).
        assert_eq!(height, 29);
        assert_eq!(q.lines().count(), 29);
        assert!(!q.contains('█') && !q.contains('▀'), "no block glyphs: background colours only");
    }
}
