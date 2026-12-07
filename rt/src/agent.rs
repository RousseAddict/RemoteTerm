//! The Agent tab, server side: reads the transcript of the Claude session a device is looking at,
//! sends its timeline, pushes what changes every second, and answers step details and the list
//! of past conversations.
//!
//! It runs in the remote server process (the session daemon never reads transcripts), with one
//! view per connection. Transcripts are only read, and only under Claude Code's `projects`
//! folder. See [`crate::transcript`] for how records become timeline items.

use crate::json::{self, Value};
use crate::transcript::{self, Timeline};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// How much of the end of a transcript is read when the tab opens, and how much more each
/// "load earlier" adds.
pub const CHUNK: u64 = 1 << 20;
/// "Load earlier" stops there (bytes from the end).
pub const MAX_BACK: u64 = 16 << 20;
/// Past conversations listed (newest first).
const HISTORY_MAX: usize = 50;
/// Background sub-agents checked per poll.
const AGENT_CHECKS: usize = 8;

/// Photos sent from a phone for Claude: at most 8 MB, JPEG/PNG/GIF/WebP (checked by their first
/// bytes), named by the server, readable only by the user, deleted after 7 days.
pub const UPLOAD_MAX: usize = 8 << 20;
const UPLOAD_KEEP_SECS: u64 = 7 * 86400;

/// The file extension for an image's bytes, if it is one of the accepted kinds.
pub fn image_kind(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some("gif")
    } else if b.len() > 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

/// Save a photo as `<dir>/<stem>.<ext>`. The error is a sentence for the page.
pub fn save_upload(dir: &Path, bytes: &[u8], stem: &str) -> Result<PathBuf, String> {
    if bytes.len() > UPLOAD_MAX {
        return Err("That photo is too big (8 MB at most).".into());
    }
    let ext = image_kind(bytes).ok_or("Only photos (JPEG, PNG, GIF or WebP) can be sent.")?;
    let fail = |e: io::Error| format!("Couldn't save the photo on the Mac: {e}");
    fs::create_dir_all(dir).map_err(fail)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(fail)?;
    clean_uploads(dir);
    let path = dir.join(format!("{stem}.{ext}"));
    let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).map_err(fail)?;
    f.write_all(bytes).map_err(fail)?;
    Ok(path)
}

/// Delete photos older than 7 days.
pub fn clean_uploads(dir: &Path) {
    let now = SystemTime::now();
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let age = e.metadata().ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok()).and_then(|t| now.duration_since(t).ok());
        if age.is_some_and(|a| a.as_secs() > UPLOAD_KEEP_SECS) {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// Claude Code's folder: `$CLAUDE_CONFIG_DIR`, or `~/.claude`.
pub fn claude_dir(home: &str) -> PathBuf {
    match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => Path::new(home).join(".claude"),
    }
}

/// The transcript at `path`, resolved, if it is a `.jsonl` file under Claude Code's `projects`
/// folder (nothing else is ever read for a device).
pub fn allowed(path: &Path, home: &str) -> Option<PathBuf> {
    let root = claude_dir(home).join("projects").canonicalize().ok()?;
    let p = path.canonicalize().ok()?;
    let ok = p.starts_with(&root) && p != root && p.extension().is_some_and(|e| e == "jsonl") && p.is_file();
    ok.then_some(p)
}

/// A conversation file name as Claude Code writes them: `<uuid>.jsonl`.
fn conversation_name(name: &str) -> bool {
    name.strip_suffix(".jsonl")
        .is_some_and(|id| id.len() == 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
}

fn file_id(path: &Path) -> String {
    path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string()
}

/// What a device is looking at: one transcript, read from `start` to `end` (complete lines).
pub struct View {
    /// rt session id.
    pub session: String,
    pub path: PathBuf,
    /// A past conversation (read-only on the page).
    pub past: bool,
    cwd: String,
    home: String,
    timeline: Timeline,
    start: u64,
    end: u64,
    ino: u64,
}

impl View {
    /// Open `path` (already checked with [`allowed`]) and read its last `back` bytes.
    pub fn open(session: &str, path: PathBuf, cwd: &str, home: &str, past: bool, back: u64) -> io::Result<View> {
        let mut v = View {
            session: session.to_string(),
            path,
            past,
            cwd: cwd.to_string(),
            home: home.to_string(),
            timeline: Timeline::new(cwd, home),
            start: 0,
            end: 0,
            ino: 0,
        };
        v.load(back)?;
        Ok(v)
    }

    fn load(&mut self, back: u64) -> io::Result<()> {
        let meta = fs::metadata(&self.path)?;
        self.ino = meta.ino();
        self.timeline = Timeline::new(&self.cwd, &self.home);
        self.start = meta.len().saturating_sub(back.min(MAX_BACK));
        self.end = self.start;
        self.read_new(self.start > 0)?;
        self.check_agents();
        Ok(())
    }

    /// Feed the complete lines written since `end`. `skip_partial`: the first line may be cut
    /// (reading started in the middle of the file), so drop it.
    fn read_new(&mut self, skip_partial: bool) -> io::Result<bool> {
        let mut f = File::open(&self.path)?;
        let len = f.metadata()?.len();
        if len <= self.end {
            return Ok(false);
        }
        f.seek(SeekFrom::Start(self.end))?;
        let mut buf = Vec::with_capacity((len - self.end) as usize);
        f.take(len - self.end).read_to_end(&mut buf)?;
        let mut pos = 0;
        if skip_partial {
            match buf.iter().position(|&b| b == b'\n') {
                Some(i) => pos = i + 1,
                None => return Ok(false),
            }
        }
        let mut fed = false;
        while let Some(i) = buf[pos..].iter().position(|&b| b == b'\n') {
            let line = String::from_utf8_lossy(&buf[pos..pos + i]);
            self.timeline.push_line(&line, self.end + pos as u64);
            pos += i + 1;
            fed = true;
        }
        self.end += pos as u64; // a last line still being written is read next time
        Ok(fed)
    }

    /// Background sub-agents whose metadata says they finished (Claude Code doesn't always log
    /// a notification for them).
    fn check_agents(&mut self) {
        let dir = self.path.with_extension("").join("subagents");
        for (tool, agent) in self.timeline.running_agents().into_iter().take(AGENT_CHECKS) {
            let meta = dir.join(format!("agent-{agent}.meta.json"));
            let finished = fs::read_to_string(meta).ok().and_then(|t| json::parse(&t).ok()).is_some_and(|m| m.get("finished") == Some(&Value::Bool(true)));
            if finished {
                self.timeline.agent_finished(&tool);
            }
        }
    }

    /// The whole view as the page's `agent` message.
    pub fn full_json(&mut self) -> String {
        self.timeline.take_changes();
        let all = self.timeline.items_json(0..self.timeline.items.len());
        self.message("agent", &all)
    }

    fn message(&self, t: &str, items: &str) -> String {
        format!(
            r#"{{"t":"{t}","id":{},"file":{},"title":{},"version":{},"past":{},"more":{},"items":{items}}}"#,
            json::quote(&self.session),
            json::quote(&file_id(&self.path)),
            json::quote(&self.timeline.title),
            json::quote(&self.timeline.version),
            self.past,
            self.start > 0 && self.start + MAX_BACK > self.file_len(),
        )
    }

    fn file_len(&self) -> u64 {
        fs::metadata(&self.path).map(|m| m.len()).unwrap_or(self.end)
    }

    /// Read what was written since the last poll. Returns the message to send: `agent_items`
    /// with the new and changed items, or a whole `agent` message when the file was replaced.
    pub fn poll(&mut self) -> io::Result<Option<String>> {
        let meta = fs::metadata(&self.path)?;
        if meta.ino() != self.ino || meta.len() < self.end {
            let back = self.end.saturating_sub(self.start).max(CHUNK);
            self.load(back)?;
            return Ok(Some(self.full_json()));
        }
        self.read_new(false)?;
        self.check_agents();
        let changed = self.timeline.take_changes();
        if changed.is_empty() {
            return Ok(None);
        }
        let items = self.timeline.items_json(changed);
        Ok(Some(self.message("agent_items", &items)))
    }

    /// "Load earlier": read one more chunk from the end and send everything again.
    pub fn more(&mut self) -> io::Result<String> {
        let back = self.file_len().saturating_sub(self.start) + CHUNK;
        self.load(back)?;
        Ok(self.full_json())
    }

    /// The details of one step (the page's `step` message).
    pub fn step(&self, tool_id: &str) -> Option<String> {
        let tool = self.timeline.tool(tool_id)?;
        let use_line = read_line_at(&self.path, tool.use_at)?;
        let result_line = tool.result_at.and_then(|at| read_line_at(&self.path, at));
        transcript::tool_detail(&use_line, result_line.as_deref(), tool_id)
    }
}

fn read_line_at(path: &Path, offset: u64) -> Option<String> {
    let mut f = File::open(path).ok()?;
    f.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = Vec::new();
    BufReader::new(f).take(transcript::LINE_MAX as u64).read_until(b'\n', &mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).trim_end_matches('\n').to_string())
}

/// The other conversations in the same project folder as `current` (newest first), as the
/// page's `history` message: Claude Code's title (or the first prompt), last change, size.
pub fn history_json(session: &str, current: &Path) -> String {
    let dir = current.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut files: Vec<(u64, u64, PathBuf)> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(conversation_name))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            let mtime = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
            m.is_file().then(|| (mtime, m.len(), e.path()))
        })
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    let list: Vec<String> = files
        .iter()
        .take(HISTORY_MAX)
        .map(|(mtime, size, path)| {
            format!(
                r#"{{"file":{},"title":{},"at":{mtime},"size":{size}}}"#,
                json::quote(&file_id(path)),
                json::quote(&conversation_title(path))
            )
        })
        .collect();
    format!(
        r#"{{"t":"history","id":{},"current":{},"list":[{}]}}"#,
        json::quote(session),
        json::quote(&file_id(current)),
        list.join(",")
    )
}

/// A past conversation of the same project as `current`, by file name (`<uuid>.jsonl`).
pub fn past_path(current: &Path, name: &str) -> Option<PathBuf> {
    if !conversation_name(name) {
        return None;
    }
    let p = current.parent()?.join(name);
    p.is_file().then_some(p)
}

/// The skills Claude Code offers in a session, as the page's `commands` message:
/// `{"t":"commands","id":…,"skills":[[name, description], …]}`. Claude Code records the list it
/// shows the model (`skill_listing`, names as typed after `/`, e.g. `plugin-dev:create-plugin`)
/// at the start of each conversation. Before the first prompt there is no transcript yet, so the
/// newest other conversation of the project is used.
pub fn skills_json(session: &str, transcript: &Path, home: &str) -> String {
    let root = claude_dir(home).join("projects").canonicalize().ok();
    let dir = transcript.parent().and_then(|d| d.canonicalize().ok()).filter(|d| root.as_ref().is_some_and(|r| d.starts_with(r) && d != r));
    let mut skills = Vec::new();
    if let Some(dir) = dir {
        let mut candidates: Vec<(u64, PathBuf)> = fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_str().is_some_and(conversation_name))
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs(), e.path())))
            .collect();
        candidates.sort_by_key(|c| std::cmp::Reverse(c.0));
        let current = transcript.file_name().map(|n| dir.join(n));
        let ordered = current.iter().cloned().chain(candidates.into_iter().map(|c| c.1).filter(|p| Some(p) != current.as_ref()));
        for path in ordered.take(6) {
            if let Some(found) = skill_listing(&path) {
                skills = found;
                break;
            }
        }
    }
    let list: Vec<String> = skills.iter().map(|(n, d)| format!("[{},{}]", json::quote(n), json::quote(d))).collect();
    format!(r#"{{"t":"commands","id":{},"skills":[{}]}}"#, json::quote(session), list.join(","))
}

/// The skills of a conversation's `skill_listing` record (near its start), as (name, description).
fn skill_listing(path: &Path) -> Option<Vec<(String, String)>> {
    const HEAD: u64 = 2 << 20;
    let f = File::open(path).ok()?;
    let line = BufReader::new(f.take(HEAD))
        .lines()
        .map_while(Result::ok)
        .find(|l| l.len() < transcript::LINE_MAX && l.contains("\"type\":\"skill_listing\""))?;
    let r = json::parse(&line).ok()?;
    let content = r.get("attachment")?.str_of("content").to_string();
    let valid = |n: &str| !n.is_empty() && n.len() <= 80 && n.chars().all(|c| c.is_ascii_alphanumeric() || ":_.-".contains(c));
    let skills: Vec<(String, String)> = content
        .lines()
        .filter_map(|l| l.strip_prefix("- "))
        .filter_map(|l| l.split_once(": ").or(Some((l, ""))))
        .filter(|(n, _)| valid(n))
        .map(|(n, d)| (n.to_string(), crate::claude::snippet(d, 160)))
        .collect();
    (!skills.is_empty()).then_some(skills)
}

/// Claude Code's title for a conversation (its last `ai-title`, near the end of the file), or
/// its first prompt.
fn conversation_title(path: &Path) -> String {
    const TAIL: u64 = 256 << 10;
    let Ok(mut f) = File::open(path) else { return String::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(len.saturating_sub(TAIL))).is_ok() && f.take(TAIL).read_to_end(&mut buf).is_ok() {
        let text = String::from_utf8_lossy(&buf);
        if let Some(t) = text.lines().rev().filter(|l| l.starts_with("{\"type\":\"ai-title\"")).find_map(|l| json::parse(l).ok()) {
            return t.str_of("aiTitle").to_string();
        }
    }
    // No title near the end: the first prompt.
    let Ok(f) = File::open(path) else { return String::new() };
    let mut t = Timeline::new("", "");
    let mut offset = 0;
    for line in BufReader::new(f.take(TAIL)).lines().map_while(Result::ok) {
        t.push_line(&line, offset);
        offset += line.len() as u64 + 1;
        if !t.title.is_empty() {
            return t.title;
        }
        if let Some(text) = t.items.iter().find_map(|it| match &it.kind {
            transcript::Kind::You { text, .. } => Some(text.clone()),
            _ => None,
        }) {
            return crate::claude::snippet(&text, 120);
        }
    }
    String::new()
}
