//! Wire protocol between clients and the daemon (Unix socket).
//!
//! Frame = `[type: u8][len: u32 BE][payload]`. The first frame of a connection is a request
//! (`ATTACH`, `LIST`, `KILL`) whose payload starts with the protocol version.
use std::io::{self, Read, Write};

/// v2: `SIZE` messages and 0x0 `RESIZE` (client in the background, doesn't count for sizing).
pub const VERSION: u16 = 2;
const MAX_FRAME: usize = 8 << 20;

// client -> daemon
pub const ATTACH: u8 = 0x10;
pub const LIST: u8 = 0x11;
pub const KILL: u8 = 0x12;
/// Plain-text contents of a session's visible screen.
pub const SCREEN: u8 = 0x13;
/// Type bytes into a session (as if from its keyboard).
pub const SEND: u8 = 0x14;
/// A Claude Code hook event for a session (from `rt hook`), see [`HookEvent`].
pub const HOOK: u8 = 0x15;
pub const INPUT: u8 = 0x20;
/// `rows u16, cols u16`. 0x0 = this client is in the background: it no longer counts for the
/// session size (a phone that locks must give the Mac its full window back).
pub const RESIZE: u8 = 0x21;
pub const DETACH: u8 = 0x22;
// daemon -> client
pub const ATTACHED: u8 = 0x30;
pub const OUTPUT: u8 = 0x31;
pub const EXIT: u8 = 0x32;
pub const ERROR: u8 = 0x33;
pub const REPLY: u8 = 0x34;
/// The session's effective size (`rows u16, cols u16`), sent on attach and whenever it changes.
/// Terminal windows ignore it; web clients size their terminal to it.
pub const SIZE: u8 = 0x35;

pub fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// Write a whole frame with a single `write_all`, so concurrent writers (behind a mutex) never interleave.
pub fn write_frame<W: Write>(w: &mut W, ty: u8, payload: &[u8]) -> io::Result<()> {
    let mut buf = Vec::with_capacity(5 + payload.len());
    buf.push(ty);
    buf.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    buf.extend_from_slice(payload);
    w.write_all(&buf)
}

pub fn read_frame<R: Read>(r: &mut R) -> io::Result<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 5];
    r.read_exact(&mut hdr)?;
    let len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    if len > MAX_FRAME {
        return Err(invalid("frame too large"));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok((hdr[0], payload))
}

#[derive(Default)]
pub struct Enc(pub Vec<u8>);

impl Enc {
    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn str(&mut self, s: &str) -> &mut Self {
        self.bytes(s.as_bytes())
    }
    pub fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
        self
    }
}

pub struct Dec<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Dec<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Dec { b, pos: 0 }
    }
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.b.len() - self.pos < n {
            return Err(invalid("truncated payload"));
        }
        let s = &self.b[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    pub fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn u16(&mut self) -> io::Result<u16> {
        let s = self.take(2)?;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }
    pub fn u32(&mut self) -> io::Result<u32> {
        let s = self.take(4)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    pub fn i32(&mut self) -> io::Result<i32> {
        Ok(self.u32()? as i32)
    }
    pub fn str(&mut self) -> io::Result<String> {
        Ok(String::from_utf8_lossy(self.bytes()?).into_owned())
    }
    pub fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    /// Every request starts with the protocol version; reject mismatches clearly
    /// (e.g. a new client talking to an old daemon after an upgrade).
    pub fn version(&mut self) -> io::Result<()> {
        let v = self.u16()?;
        if v != VERSION {
            return Err(invalid(format!(
                "protocol version mismatch (client {v}, daemon {VERSION}): end old sessions or restart the daemon"
            )));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClientKind {
    /// A terminal window on this Mac. Closing it may end an idle session (native behaviour).
    Local = 0,
    /// Phone / browser (M2+). Never ends a session by disconnecting.
    Remote = 1,
}

#[derive(Clone, Debug)]
pub struct AttachReq {
    /// true: create a new session; false: attach to `target` (empty = most recent detached).
    pub create: bool,
    pub kind: ClientKind,
    pub rows: u16,
    pub cols: u16,
    pub target: String,
    pub name: String,
    pub cwd: String,
    pub shell: String,
    /// `KEY=VALUE` entries for the new shell.
    pub env: Vec<String>,
}

impl AttachReq {
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Enc::default();
        e.u16(VERSION)
            .u8(self.create as u8)
            .u8(self.kind as u8)
            .u16(self.rows)
            .u16(self.cols)
            .str(&self.target)
            .str(&self.name)
            .str(&self.cwd)
            .str(&self.shell)
            .u32(self.env.len() as u32);
        for kv in &self.env {
            e.str(kv);
        }
        e.0
    }

    pub fn decode(p: &[u8]) -> io::Result<Self> {
        let mut d = Dec::new(p);
        d.version()?;
        let create = d.u8()? != 0;
        let kind = if d.u8()? == 1 { ClientKind::Remote } else { ClientKind::Local };
        let rows = d.u16()?;
        let cols = d.u16()?;
        let target = d.str()?;
        let name = d.str()?;
        let cwd = d.str()?;
        let shell = d.str()?;
        let n = d.u32()? as usize;
        let mut env = Vec::with_capacity(n.min(4096));
        for _ in 0..n {
            env.push(d.str()?);
        }
        Ok(AttachReq { create, kind, rows, cols, target, name, cwd, shell, env })
    }
}

/// Payload of a simple request (`LIST`, `KILL`): version + one string argument.
pub fn simple_request(arg: &str) -> Vec<u8> {
    let mut e = Enc::default();
    e.u16(VERSION).str(arg);
    e.0
}

/// Payload of `SEND`: version + target + raw bytes.
pub fn send_request(target: &str, data: &[u8]) -> Vec<u8> {
    let mut e = Enc::default();
    e.u16(VERSION).str(target).bytes(data);
    e.0
}

pub fn resize_payload(rows: u16, cols: u16) -> Vec<u8> {
    let mut e = Enc::default();
    e.u16(rows).u16(cols);
    e.0
}

/// What `rt hook` tells the daemon about one Claude Code hook event (already summarised: the
/// daemon never sees file contents or tool output).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HookEvent {
    /// The rt session the hook ran in (`$RT_SESSION`).
    pub target: String,
    /// `hook_event_name`, e.g. `PreToolUse`.
    pub event: String,
    /// `notification_type` for notifications (`permission_prompt`, `idle_prompt`…).
    pub kind: String,
    /// The tool call, summarised: `Bash: npm test`, `Edit: src/app.ts`.
    pub activity: String,
    /// One line of text: the prompt, the notification message or Claude's last reply.
    pub detail: String,
    /// `permission_mode` (default, acceptEdits, plan, auto…).
    pub mode: String,
    /// Claude's working directory.
    pub cwd: String,
    /// `transcript_path` (for the activity view).
    pub transcript: String,
    /// `tool_name`.
    pub tool: String,
    /// The pending request's full `tool_input` as compact JSON (permission requests, questions,
    /// plans only), long strings capped. Shown on paired devices so approving is informed.
    pub request: String,
    /// Background tasks still running at `Stop` (Claude is done but not idle).
    pub background: u32,
    /// `StopFailure`: what went wrong (rate limit, API error…).
    pub error: String,
}

impl HookEvent {
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Enc::default();
        e.u16(VERSION).str(&self.target).str(&self.event).str(&self.kind).str(&self.activity).str(&self.detail).str(&self.mode);
        e.str(&self.cwd).str(&self.transcript).str(&self.tool).str(&self.request).u32(self.background).str(&self.error);
        e.0
    }

    pub fn decode(p: &[u8]) -> io::Result<Self> {
        let mut d = Dec::new(p);
        d.version()?;
        let mut ev = HookEvent { target: d.str()?, event: d.str()?, kind: d.str()?, activity: d.str()?, detail: d.str()?, mode: d.str()?, ..Default::default() };
        // Fields added later are optional, so an older `rt hook` still talks to a newer daemon.
        ev.cwd = d.str().unwrap_or_default();
        ev.transcript = d.str().unwrap_or_default();
        ev.tool = d.str().unwrap_or_default();
        ev.request = d.str().unwrap_or_default();
        ev.background = d.u32().unwrap_or(0);
        ev.error = d.str().unwrap_or_default();
        Ok(ev)
    }
}
