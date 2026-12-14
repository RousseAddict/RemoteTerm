//! The session daemon: owns the PTYs, mirrors each screen into a vt100 model, and serves clients.
//!
//! Threads: one accept loop, one handler per connection, one PTY reader per session and one
//! writer per attached client. (Plain blocking I/O: poll/kqueue are unreliable on macOS ptys.)
//!
//! Policies:
//! - Resize: the PTY takes the smallest size among attached clients that are in the foreground
//!   (a phone in the background reports 0x0 and doesn't count). Every client is told the
//!   effective size; clients larger than it get a fresh snapshot so stale content is cleared.
//! - Closing a local window: if it was the last client and the shell is idle at its prompt,
//!   the session ends (like closing a normal terminal). If a program is running (claude, vim…),
//!   the session stays alive, detached, and can be re-attached with `rt attach`.
//! - The daemon exits by itself when no sessions are left.
use crate::paths::Paths;
use crate::proto::{self, AttachReq, ClientKind, Dec, Enc};
use crate::{claude, json, lock, pty, term};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::num::NonZeroU16;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::ExitStatusExt;
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The screen model keeps no scrollback: snapshots only need the visible screen, and the local
/// terminal keeps its own native scrollback. (vt100 cells are 32 bytes each, so 2000 lines of
/// history at 160 columns would cost ~10 MB per session.) Phone history (M2) will use a compact
/// plain-text ring buffer instead.
const SCROLLBACK_LINES: usize = 0;
/// Max queued output chunks per client before it is considered lagging and resynced by snapshot.
const CLIENT_QUEUE: usize = 256;
const IDLE_EXIT_AFTER: Duration = Duration::from_secs(3);
/// Time after the last hook event before the screen is used to double-check Claude's state.
const CLAUDE_SETTLE: Duration = Duration::from_secs(3);

struct Daemon {
    sessions: Mutex<BTreeMap<u32, Arc<Session>>>,
    /// Unix time of the last keystroke from a terminal window (0 = none yet): someone is at
    /// the Mac, so the phone doesn't need to alert.
    last_local_input: AtomicU64,
    next_session: AtomicU32,
    next_client: AtomicU64,
    connections: AtomicUsize,
    started: Instant,
}

struct Session {
    id: u32,
    name: String,
    pid: i32,
    cwd: String,
    created: SystemTime,
    master: OwnedFd,
    writer: Mutex<File>,
    exit_code: Mutex<Option<i32>>,
    inner: Mutex<Inner>,
    /// Unix time in milliseconds of the session's last output (a quiet "working" Claude may be stuck).
    last_output: AtomicU64,
    /// What Claude Code is doing in this session, from its hooks (M3). None = no Claude here.
    /// Lock order: `claude` before `inner`, never the reverse.
    claude: Mutex<Option<Claude>>,
}

/// Claude Code's state in a session, as reported by `rt hook`.
struct Claude {
    /// "idle" (ready, nothing asked yet), "working", "needs" (waiting for the user), "done"
    /// (finished its turn, waiting for the next prompt) or "error" (the turn failed: rate limit…).
    state: &'static str,
    /// What "needs" waits for: "permission", "question" or "plan".
    need: &'static str,
    /// When `state` last changed.
    since: SystemTime,
    /// When the current turn started (last prompt).
    turn: SystemTime,
    last_event: Instant,
    /// Current or last tool call, e.g. "Bash: npm test".
    activity: String,
    /// The prompt (working), the notification (needs) or Claude's last reply (done).
    detail: String,
    /// Permission mode (default, acceptEdits, plan, auto…).
    mode: String,
    /// Tool of the pending request, and its full input as compact JSON (needs only).
    tool: String,
    request: String,
    cwd: String,
    transcript: String,
    /// Background tasks still running when the turn ended.
    background: u32,
    error: String,
}

impl Claude {
    fn set(&mut self, state: &'static str) {
        if self.state != state {
            self.state = state;
            self.since = SystemTime::now();
        }
        if state != "needs" {
            self.need = "";
            self.request.clear();
        }
    }

    fn to_json(&self) -> String {
        // The request was produced by `rt hook`; re-parse it so only valid JSON is passed on.
        let request = json::parse(&self.request).map(|v| v.to_compact()).unwrap_or_else(|_| "null".into());
        format!(
            r#"{{"state":{},"need":{},"since":{},"turn":{},"activity":{},"detail":{},"mode":{},"tool":{},"request":{},"cwd":{},"transcript":{},"background":{},"error":{}}}"#,
            json::quote(self.state),
            json::quote(self.need),
            unix(self.since),
            unix(self.turn),
            json::quote(&self.activity),
            json::quote(&self.detail),
            json::quote(&self.mode),
            json::quote(&self.tool),
            request,
            json::quote(&self.cwd),
            json::quote(&self.transcript),
            self.background,
            json::quote(&self.error)
        )
    }
}

/// Update a session's Claude state from one hook event.
fn on_hook(sess: &Session, ev: &proto::HookEvent) {
    let mut slot = lock(&sess.claude);
    if ev.event == "SessionEnd" {
        *slot = None;
        return;
    }
    let now = SystemTime::now();
    let c = slot.get_or_insert_with(|| Claude {
        state: "idle",
        need: "",
        since: now,
        turn: now,
        last_event: Instant::now(),
        activity: String::new(),
        detail: String::new(),
        mode: String::new(),
        tool: String::new(),
        request: String::new(),
        cwd: String::new(),
        transcript: String::new(),
        background: 0,
        error: String::new(),
    });
    c.last_event = Instant::now();
    for (field, value) in [(&mut c.mode, &ev.mode), (&mut c.cwd, &ev.cwd), (&mut c.transcript, &ev.transcript)] {
        if !value.is_empty() {
            *field = value.clone();
        }
    }
    let waiting = |c: &mut Claude, need: &'static str| {
        c.set("needs");
        c.need = need;
        c.tool = ev.tool.clone();
        c.request = ev.request.clone();
        c.activity = ev.activity.clone();
    };
    match ev.event.as_str() {
        "SessionStart" => {
            c.set("idle");
            c.activity.clear();
            c.detail.clear();
            c.error.clear();
        }
        "UserPromptSubmit" => {
            c.set("working");
            c.since = now; // a new turn starts the clock again
            c.turn = now;
            c.activity.clear();
            c.error.clear();
            c.background = 0;
            c.detail = ev.detail.clone();
        }
        "PreToolUse" if ev.tool == "AskUserQuestion" => waiting(c, "question"),
        "PreToolUse" if ev.tool == "ExitPlanMode" => waiting(c, "plan"),
        "PreToolUse" => {
            c.set("working");
            c.activity = ev.activity.clone();
        }
        // Claude Code 2.1.322 also sends a permission request for its own question and plan
        // dialogs: they stay a question and a plan.
        "PermissionRequest" if ev.tool == "AskUserQuestion" => waiting(c, "question"),
        "PermissionRequest" if ev.tool == "ExitPlanMode" => waiting(c, "plan"),
        "PermissionRequest" => waiting(c, "permission"),
        "Notification" if ev.kind == "permission_prompt" && c.state != "needs" => {
            c.set("needs");
            c.need = "permission";
            if c.activity.is_empty() {
                c.detail = ev.detail.clone();
            }
        }
        "PostToolUse" | "PostToolUseFailure" if c.state == "needs" => c.set("working"),
        "Stop" => {
            c.set("done");
            c.activity.clear();
            c.detail = ev.detail.clone();
            c.background = ev.background;
        }
        "StopFailure" => {
            c.set("error");
            c.error = if ev.error.is_empty() { "API error".into() } else { ev.error.clone() };
        }
        _ => {}
    }
}

/// Safety net for the hooks, which don't report everything (a permission answered "no" with Esc,
/// an interrupted turn, Claude exiting without SessionEnd). A few seconds after the last event,
/// the screen decides: a choice menu = needs you, the spinner or "esc to interrupt" = working, neither = idle;
/// and the shell back at its prompt = Claude is gone.
fn check_claude(sess: &Session) {
    let mut slot = lock(&sess.claude);
    let Some(c) = slot.as_mut() else { return };
    if c.last_event.elapsed() < CLAUDE_SETTLE {
        return;
    }
    if pty::foreground_pgrp(sess.master.as_raw_fd()) == Some(sess.pid) {
        *slot = None;
        return;
    }
    if c.state == "working" || c.state == "needs" {
        let screen = lock(&sess.inner).parser.screen().contents();
        if claude::shows_choice_menu(&screen) {
            c.set("needs");
        } else if claude::shows_busy(&screen) {
            c.set("working");
        } else {
            c.set("idle");
        }
    }
}

struct Inner {
    parser: vt100::Parser,
    rows: u16,
    cols: u16,
    clients: HashMap<u64, Slot>,
    alive: bool,
}

/// What a client writer thread sends to its client.
enum Msg {
    Output(Vec<u8>),
    Size(u16, u16),
}

struct Slot {
    tx: SyncSender<Msg>,
    resync: Arc<AtomicBool>,
    /// The client's own screen size; 0x0 while it is in the background.
    rows: u16,
    cols: u16,
    kind: ClientKind,
}

impl Slot {
    fn counts_for_size(&self) -> bool {
        self.rows > 0 && self.cols > 0
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

macro_rules! log {
    ($($arg:tt)*) => { eprintln!("[{}] {}", now(), format!($($arg)*)) };
}

fn nz(v: u16) -> NonZeroU16 {
    NonZeroU16::new(v.max(1)).unwrap_or(NonZeroU16::MIN)
}

/// Escape sequences that redraw the current screen on a client terminal.
fn snapshot(parser: &vt100::Parser) -> Vec<u8> {
    let screen = parser.screen();
    let mut out = Vec::new();
    if screen.alternate_screen() {
        out.extend_from_slice(b"\x1b[?1049h");
    }
    // state_formatted clears attributes + screen, draws all rows, restores cursor and input modes.
    out.extend_from_slice(screen.state_formatted().as_bytes());
    out
}

/// Queue a message for a client; if its queue is full, mark it for a snapshot resync instead
/// (the resync sends the current size and screen, so nothing that matters is lost).
fn push(slot: &Slot, msg: Msg) {
    if slot.resync.load(Ordering::Acquire) {
        return;
    }
    if let Err(TrySendError::Full(_)) = slot.tx.try_send(msg) {
        slot.resync.store(true, Ordering::Release);
    }
}

/// Apply the "smallest screen in the foreground wins" policy. Returns true if the size changed
/// (every client was then told the new size, and those of another size got a snapshot).
fn apply_size(sess: &Session, inner: &mut Inner) -> bool {
    let Some((rows, cols)) = inner
        .clients
        .values()
        .filter(|s| s.counts_for_size())
        .map(|s| (s.rows, s.cols))
        .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1)))
    else {
        return false; // nobody in the foreground: keep the last size
    };
    if (rows, cols) == (inner.rows, inner.cols) {
        return false;
    }
    if let Err(e) = pty::set_size(sess.master.as_raw_fd(), rows, cols) {
        log!("session {}: resize failed: {e}", sess.id);
        return false;
    }
    inner.parser.set_size(nz(rows), nz(cols));
    inner.rows = rows;
    inner.cols = cols;
    let snap = snapshot(&inner.parser);
    for slot in inner.clients.values() {
        push(slot, Msg::Size(rows, cols));
        if (slot.rows, slot.cols) != (rows, cols) {
            push(slot, Msg::Output(snap.clone()));
        }
    }
    true
}

pub fn run(paths: &Paths, foreground: bool) -> io::Result<()> {
    if !foreground {
        // Detach: the spawning client waits for this parent; the daemon is re-parented to launchd.
        match unsafe { libc::fork() } {
            -1 => return Err(io::Error::last_os_error()),
            0 => unsafe {
                libc::setsid();
            },
            _ => std::process::exit(0),
        }
    }
    unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
    close_inherited_fds();
    paths.ensure()?;

    // Single instance: wait for any previous daemon to release the lock (it may be exiting).
    let lockfile = OpenOptions::new().create(true).truncate(false).write(true).open(paths.lock())?;
    if unsafe { libc::flock(lockfile.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let sock_path = paths.socket();
    let _ = fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path)?;
    fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600))?;
    log!("daemon started, pid {}", std::process::id());

    let d = Arc::new(Daemon {
        sessions: Mutex::new(BTreeMap::new()),
        last_local_input: AtomicU64::new(0),
        next_session: AtomicU32::new(1),
        next_client: AtomicU64::new(1),
        connections: AtomicUsize::new(0),
        started: Instant::now(),
    });

    {
        // Housekeeping: keep each terminal at rt's size, and exit when there is nothing left to serve.
        let d = d.clone();
        let sock_path = sock_path.clone();
        thread::spawn(move || loop {
            thread::sleep(Duration::from_millis(300));
            let sessions: Vec<Arc<Session>> = lock(&d.sessions).values().cloned().collect();
            for sess in &sessions {
                enforce_size(sess);
                check_claude(sess);
            }
            let idle = sessions.is_empty() && d.connections.load(Ordering::SeqCst) == 0;
            if idle && d.started.elapsed() > IDLE_EXIT_AFTER {
                let _ = fs::remove_file(&sock_path);
                log!("no sessions left, daemon exiting");
                std::process::exit(0);
            }
        });
    }

    for conn in listener.incoming() {
        match conn {
            Ok(stream) => {
                d.connections.fetch_add(1, Ordering::SeqCst);
                let d = d.clone();
                thread::spawn(move || {
                    if let Err(e) = handle(&d, stream)
                        && e.kind() != io::ErrorKind::UnexpectedEof
                    {
                        log!("connection error: {e}");
                    }
                    d.connections.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(e) => log!("accept failed: {e}"),
        }
    }
    Ok(())
}

/// Put the terminal back to rt's size if something else changed it. macOS's bash 3.2 reads the
/// window size and writes it back when a command finishes (TIOCGWINSZ then TIOCSWINSZ): a resize
/// landing in between (a phone attaching or rotating) is undone with the stale size, leaving the
/// shell at the wrong size until the next resize. Checking costs one ioctl per session.
fn enforce_size(sess: &Session) {
    let inner = lock(&sess.inner);
    if !inner.alive {
        return;
    }
    let fd = sess.master.as_raw_fd();
    let want = (inner.rows, inner.cols);
    if let Some(actual) = term::window_size(fd)
        && actual != want
        && pty::set_size(fd, want.0, want.1).is_ok()
    {
        log!("session {}: terminal size was changed to {}x{} behind rt's back, restored {}x{}", sess.id, actual.1, actual.0, want.1, want.0);
    }
}

/// Close every descriptor inherited from whoever started the daemon (except stdio). The
/// daemon outlives its launcher, and stray descriptors (e.g. another terminal's PTY leaked by a
/// multithreaded launcher) must not end up held by the daemon and its shells for hours.
fn close_inherited_fds() {
    let max = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
    let max = if max <= 0 { 1024 } else { max.min(65536) as i32 };
    for fd in 3..max {
        unsafe { libc::close(fd) };
    }
}

fn handle(d: &Arc<Daemon>, mut sock: UnixStream) -> io::Result<()> {
    let (ty, payload) = proto::read_frame(&mut sock)?;
    let result = match ty {
        proto::ATTACH => match AttachReq::decode(&payload) {
            Ok(req) => return attach(d, sock, req),
            Err(e) => Err(e),
        },
        proto::LIST => Dec::new(&payload).version().map(|_| list(d)),
        proto::KILL => {
            let mut dec = Dec::new(&payload);
            dec.version().and_then(|_| dec.str()).and_then(|t| kill(d, &t))
        }
        proto::SCREEN => {
            let mut dec = Dec::new(&payload);
            dec.version().and_then(|_| dec.str()).and_then(|t| find_session(d, &t)).map(|s| {
                let inner = lock(&s.inner);
                inner.parser.screen().contents()
            })
        }
        proto::SEND => {
            let mut dec = Dec::new(&payload);
            dec.version().and_then(|_| {
                let target = dec.str()?;
                let data = dec.bytes()?;
                let sess = find_session(d, &target)?;
                lock(&sess.writer).write_all(data)?;
                Ok(format!("sent {} bytes to session {}\n", data.len(), sess.id))
            })
        }
        proto::HOOK => proto::HookEvent::decode(&payload).and_then(|ev| {
            let sess = find_session(d, &ev.target)?;
            on_hook(&sess, &ev);
            Ok(String::new())
        }),
        _ => Err(proto::invalid(format!("unknown request {ty:#x}"))),
    };
    match result {
        Ok(reply) => proto::write_frame(&mut sock, proto::REPLY, reply.as_bytes()),
        Err(e) => proto::write_frame(&mut sock, proto::ERROR, e.to_string().as_bytes()),
    }
}

fn create_session(d: &Arc<Daemon>, req: &AttachReq) -> io::Result<Arc<Session>> {
    let id = d.next_session.fetch_add(1, Ordering::SeqCst);
    let name = if req.name.is_empty() { id.to_string() } else { req.name.clone() };
    if lock(&d.sessions).values().any(|s| s.name == name) {
        return Err(proto::invalid(format!("a session named '{name}' already exists")));
    }
    let (rows, cols) = (req.rows.max(1), req.cols.max(1));
    let (master, child) = pty::spawn(&req.shell, &req.cwd, &req.env, rows, cols, id)?;
    let reader = File::from(master.try_clone()?);
    let writer = File::from(master.try_clone()?);
    let sess = Arc::new(Session {
        id,
        name,
        pid: child.id() as i32,
        cwd: req.cwd.clone(),
        created: SystemTime::now(),
        master,
        writer: Mutex::new(writer),
        exit_code: Mutex::new(None),
        last_output: AtomicU64::new(unix_ms()),
        claude: Mutex::new(None),
        inner: Mutex::new(Inner {
            parser: vt100::Parser::new(nz(rows), nz(cols), SCROLLBACK_LINES),
            rows,
            cols,
            clients: HashMap::new(),
            alive: true,
        }),
    });
    lock(&d.sessions).insert(id, sess.clone());
    log!("session {} created (pid {}, {}x{}, {})", id, sess.pid, cols, rows, sess.cwd);
    {
        let d = d.clone();
        let sess = sess.clone();
        thread::spawn(move || pty_reader(d, sess, reader, child));
    }
    Ok(sess)
}

fn find_session(d: &Daemon, target: &str) -> io::Result<Arc<Session>> {
    let sessions = lock(&d.sessions);
    let found = if target.is_empty() {
        // Most recent session with no terminal window (a phone may be watching it).
        sessions.values().rev().find(|s| lock(&s.inner).clients.values().all(|c| c.kind != ClientKind::Local)).cloned()
    } else {
        sessions.values().find(|s| s.name == target || s.id.to_string() == target).cloned()
    };
    found.ok_or_else(|| {
        proto::invalid(if target.is_empty() {
            "no detached session (see `rt ls`)".to_string()
        } else {
            format!("no session '{target}' (see `rt ls`)")
        })
    })
}

fn pty_reader(d: Arc<Daemon>, sess: Arc<Session>, mut reader: File, mut child: Child) {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                sess.last_output.store(unix_ms(), Ordering::Relaxed);
                let mut inner = lock(&sess.inner);
                inner.parser.process(&buf[..n]);
                for slot in inner.clients.values() {
                    push(slot, Msg::Output(buf[..n].to_vec()));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break, // EIO once the shell side is closed
        }
    }
    let code = match child.wait() {
        Ok(st) => st.code().unwrap_or_else(|| 128 + st.signal().unwrap_or(0)),
        Err(_) => 1,
    };
    *lock(&sess.exit_code) = Some(code);
    {
        // Dropping the senders lets each client writer flush, send EXIT and close.
        let mut inner = lock(&sess.inner);
        inner.alive = false;
        inner.clients.clear();
    }
    lock(&d.sessions).remove(&sess.id);
    log!("session {} ended (exit {code})", sess.id);
}

fn client_writer(sess: Arc<Session>, rx: Receiver<Msg>, resync: Arc<AtomicBool>, mut sock: UnixStream) {
    while let Ok(msg) = rx.recv() {
        let sent = if resync.load(Ordering::Acquire) {
            // Lagging client: drop the backlog and send the current size and screen instead.
            while rx.try_recv().is_ok() {}
            let (size, snap) = {
                let inner = lock(&sess.inner);
                resync.store(false, Ordering::Release);
                (proto::resize_payload(inner.rows, inner.cols), snapshot(&inner.parser))
            };
            proto::write_frame(&mut sock, proto::SIZE, &size).and_then(|_| proto::write_frame(&mut sock, proto::OUTPUT, &snap))
        } else {
            match msg {
                Msg::Output(data) => proto::write_frame(&mut sock, proto::OUTPUT, &data),
                Msg::Size(rows, cols) => proto::write_frame(&mut sock, proto::SIZE, &proto::resize_payload(rows, cols)),
            }
        };
        if sent.is_err() {
            break;
        }
    }
    // Channel closed: either the session ended (send its exit code) or the client is gone.
    if let Some(code) = *lock(&sess.exit_code) {
        let _ = proto::write_frame(&mut sock, proto::EXIT, &code.to_be_bytes());
    }
    let _ = sock.shutdown(std::net::Shutdown::Both);
}

fn attach(d: &Arc<Daemon>, mut sock: UnixStream, req: AttachReq) -> io::Result<()> {
    let sess = match if req.create { create_session(d, &req) } else { find_session(d, &req.target) } {
        Ok(s) => s,
        Err(e) => return proto::write_frame(&mut sock, proto::ERROR, e.to_string().as_bytes()),
    };
    let mut ok = Enc::default();
    ok.u32(sess.id).str(&sess.name);
    proto::write_frame(&mut sock, proto::ATTACHED, &ok.0)?;

    let client_id = d.next_client.fetch_add(1, Ordering::SeqCst);
    let (tx, rx) = sync_channel(CLIENT_QUEUE);
    let resync = Arc::new(AtomicBool::new(false));
    {
        let mut inner = lock(&sess.inner);
        if !inner.alive {
            return proto::write_frame(&mut sock, proto::ERROR, b"session has ended");
        }
        let (rows, cols) = (req.rows, req.cols);
        inner.clients.insert(client_id, Slot { tx, resync: resync.clone(), rows, cols, kind: req.kind });
        // The newcomer needs the effective size and (for an existing session) the current screen.
        // apply_size already sent both if the size changed and differs from the newcomer's own.
        let changed = apply_size(&sess, &mut inner);
        let slot = &inner.clients[&client_id];
        if !changed {
            push(slot, Msg::Size(inner.rows, inner.cols));
        }
        if !req.create && (!changed || (rows, cols) == (inner.rows, inner.cols)) {
            push(slot, Msg::Output(snapshot(&inner.parser)));
        }
    }
    {
        let sess = sess.clone();
        let wsock = sock.try_clone()?;
        thread::spawn(move || client_writer(sess, rx, resync, wsock));
    }

    let mut explicit_detach = false;
    loop {
        match proto::read_frame(&mut sock) {
            Ok((proto::INPUT, data)) => {
                if req.kind == ClientKind::Local {
                    d.last_local_input.store(unix(SystemTime::now()), Ordering::Relaxed);
                }
                let _ = lock(&sess.writer).write_all(&data);
            }
            Ok((proto::RESIZE, p)) => {
                let mut dec = Dec::new(&p);
                if let (Ok(rows), Ok(cols)) = (dec.u16(), dec.u16()) {
                    let mut inner = lock(&sess.inner);
                    if let Some(slot) = inner.clients.get_mut(&client_id) {
                        // 0 in either dimension = in the background (doesn't count for sizing).
                        (slot.rows, slot.cols) = if rows == 0 || cols == 0 { (0, 0) } else { (rows, cols) };
                    }
                    apply_size(&sess, &mut inner);
                }
            }
            Ok((proto::DETACH, _)) => {
                explicit_detach = true;
                break;
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }

    let (windows_left, alive) = {
        let mut inner = lock(&sess.inner);
        inner.clients.remove(&client_id); // drops the sender: the writer thread finishes
        apply_size(&sess, &mut inner);
        (inner.clients.values().filter(|c| c.kind == ClientKind::Local).count(), inner.alive)
    };
    let _ = sock.shutdown(std::net::Shutdown::Both);
    // Closing the last terminal window of an idle shell ends it, like a normal window (a phone
    // watching it doesn't change that: it would otherwise keep a dead prompt alive forever).
    if alive && windows_left == 0 && req.kind == ClientKind::Local && !explicit_detach {
        let fg = pty::foreground_pgrp(sess.master.as_raw_fd());
        if fg == Some(sess.pid) {
            log!("session {}: window closed while idle, ending it", sess.id);
            unsafe { libc::kill(sess.pid, libc::SIGHUP) };
        } else {
            let running = fg.map(pty::proc_name).unwrap_or_default();
            log!("session {}: window closed while '{running}' runs, keeping it detached", sess.id);
        }
    }
    Ok(())
}

/// `daemon` line, then one `session` line each: id, name, windows, size, running program, start
/// folder, age, phones, Claude (JSON), created, last output, shell pid. Fields are only ever
/// appended: a new remote server may be talking to an older daemon (it lives until its last session ends).
fn list(d: &Daemon) -> String {
    let sessions = lock(&d.sessions);
    let mut out = format!(
        "daemon\t{}\t{}\t{}\n",
        std::process::id(),
        d.started.elapsed().as_secs(),
        d.last_local_input.load(Ordering::Relaxed)
    );
    for s in sessions.values() {
        let (windows, remote, rows, cols) = {
            let inner = lock(&s.inner);
            let remote = inner.clients.values().filter(|c| c.kind == ClientKind::Remote).count();
            (inner.clients.len() - remote, remote, inner.rows, inner.cols)
        };
        let running = pty::foreground_pgrp(s.master.as_raw_fd()).map(pty::proc_name).unwrap_or_default();
        let age = s.created.elapsed().map(|e| e.as_secs()).unwrap_or(0);
        // Claude's state as one JSON object (no tabs or newlines in compact JSON), or empty.
        let claude = lock(&s.claude).as_ref().map(Claude::to_json).unwrap_or_default();
        out.push_str(&format!(
            "session\t{}\t{}\t{}\t{}x{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            s.id,
            s.name,
            windows,
            cols,
            rows,
            running,
            field(&s.cwd),
            age,
            remote,
            claude,
            unix(s.created),
            s.last_output.load(Ordering::Relaxed) / 1000,
            s.pid
        ));
    }
    out
}

fn unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// A LIST field: no tabs or newlines.
fn field(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

fn kill(d: &Daemon, target: &str) -> io::Result<String> {
    if target.is_empty() {
        return Err(proto::invalid("which session? (see `rt ls`)"));
    }
    let sess = find_session(d, target)?;
    let msg = format!("session {} ({}) is ending\n", sess.id, sess.name);
    unsafe { libc::kill(sess.pid, libc::SIGHUP) };
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(1500));
        if lock(&sess.exit_code).is_none() {
            unsafe {
                if let Some(fg) = pty::foreground_pgrp(sess.master.as_raw_fd()) {
                    libc::kill(-fg, libc::SIGKILL);
                }
                libc::kill(-sess.pid, libc::SIGKILL);
                libc::kill(sess.pid, libc::SIGKILL);
            }
        }
    });
    Ok(msg)
}
