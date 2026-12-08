//! When to tell the user about a Claude session: one rule for the page's banner and sound and
//! for the iPhone app's notifications. "Needs you" and "error" as soon as they happen, "done" only
//! after a turn of at least `FINISHED_MIN` seconds (quick answers don't ping), nothing while
//! someone typed on the Mac in the last `MAC_PRESENCE` seconds (they are looking at it), and
//! nothing for what was already true when watching started.
//!
//! The remote server runs one `Watcher` over the daemon's session list and keeps the last alerts
//! in a `Log`: pages get them pushed on their WebSocket, the iPhone app polls `GET /alerts/N`
//! while it runs in the background, and only while Claude works in a session it hears about (the
//! `Log` also holds those sessions, so the app can go to sleep as soon as there is nothing left).

use crate::json::{self, Value};
use std::collections::{HashMap, VecDeque};

/// Turns shorter than this don't ping when they finish.
pub const FINISHED_MIN: u64 = 30;
/// No alerts while someone typed on the Mac this recently (seconds).
pub const MAC_PRESENCE: u64 = 60;
/// Alerts kept for devices that poll.
const KEEP: usize = 32;
/// Longest notification text, in characters.
const BODY_MAX: usize = 180;

#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    /// Increasing from 1 (0 until logged).
    pub id: u64,
    pub session: u64,
    /// The session's creation time: with `session`, names it even after its number is reused.
    pub created: u64,
    /// "needs", "error" or "done".
    pub kind: &'static str,
    pub title: String,
    pub body: String,
}

impl Alert {
    pub fn to_json(&self) -> String {
        format!(
            r#"{{"id":{},"session":{},"created":{},"kind":"{}","title":{},"body":{}}}"#,
            self.id,
            self.session,
            self.created,
            self.kind,
            json::quote(&self.title),
            json::quote(&self.body)
        )
    }
}

/// Compares successive session lists (the daemon's `list` replies).
#[derive(Default)]
pub struct Watcher {
    /// (session, created) → Claude state in the previous list; None before the first one.
    prev: Option<HashMap<(u64, u64), String>>,
}

impl Watcher {
    /// The alerts for what changed since the previous list (none for the first one). `now` is
    /// the Mac's Unix time.
    pub fn check(&mut self, list_reply: &str, now: u64) -> Vec<Alert> {
        let mut lines = list_reply.lines();
        let mac_input = lines.next().and_then(|l| l.split('\t').nth(3)).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        let mac_active = mac_input > 0 && now.saturating_sub(mac_input) < MAC_PRESENCE;
        let mut next = HashMap::new();
        let mut alerts = Vec::new();
        for f in lines.filter_map(|l| l.strip_prefix("session\t")).map(|l| l.split('\t').collect::<Vec<_>>()) {
            let num = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            let (session, created) = (num(0), num(9));
            let Some(c) = f.get(8).filter(|j| j.starts_with('{')).and_then(|j| json::parse(j).ok()) else { continue };
            let now_state = c.str_of("state").to_string();
            let was = self.prev.as_ref().map(|p| p.get(&(session, created)).map(String::as_str).unwrap_or(""));
            next.insert((session, created), now_state.clone());
            let Some(was) = was else { continue };
            if was == now_state || mac_active {
                continue;
            }
            let num_of = |k: &str| match c.get(k) {
                Some(Value::Num(n)) => n.parse::<u64>().unwrap_or(0),
                _ => 0,
            };
            let kind = match now_state.as_str() {
                "needs" => "needs",
                "error" => "error",
                "done" if was == "working" && num_of("since").saturating_sub(num_of("turn")) >= FINISHED_MIN => "done",
                _ => continue,
            };
            let project = project(c.str_of("cwd"), f.get(5).copied().unwrap_or(""));
            let title = match kind {
                "needs" => format!("Claude needs you · {project}"),
                "error" => format!("Claude stopped with an error · {project}"),
                _ => format!("Claude is done · {project}"),
            };
            alerts.push(Alert { id: 0, session, created, kind, title, body: status_line(&c) });
        }
        self.prev = Some(next);
        alerts
    }

    /// The sessions Claude is working in, as of the last list ("id@created", sorted).
    pub fn working(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.prev.iter().flatten().filter(|(_, s)| s.as_str() == "working").map(|((id, created), _)| format!("{id}@{created}")).collect();
        keys.sort();
        keys
    }
}

/// The last folder of Claude's (or else the session's) working directory.
fn project(claude_cwd: &str, session_cwd: &str) -> String {
    let dir = if claude_cwd.is_empty() { session_cwd } else { claude_cwd };
    dir.rsplit('/').find(|p| !p.is_empty()).unwrap_or("~").to_string()
}

/// One line, like the page's: what Claude asks, or what it answered (same order as `statusLine`).
fn status_line(c: &Value) -> String {
    let r = c.get("request");
    let req = |k: &str| r.map(|r| r.str_of(k)).unwrap_or("");
    let or = |a: &str, b: &str| if a.is_empty() { b.to_string() } else { a.to_string() };
    let text = match c.str_of("state") {
        "needs" => match c.str_of("need") {
            "question" => {
                let q = match r.and_then(|r| r.get("questions")) {
                    Some(Value::Arr(qs)) => qs.first().map(|q| q.str_of("question")).unwrap_or(""),
                    _ => "",
                };
                or(q, "Claude has a question")
            }
            "plan" => {
                let first = req("plan").lines().map(|l| l.trim_start_matches('#').trim()).find(|l| !l.is_empty()).unwrap_or("");
                format!("Plan: {first}")
            }
            _ if c.str_of("tool") == "Bash" && !req("command").is_empty() => req("command").to_string(),
            _ => or(c.str_of("activity"), &or(c.str_of("detail"), "Claude is waiting for you")),
        },
        "done" => or(c.str_of("detail"), "Finished"),
        "error" => or(c.str_of("error"), "The turn failed"),
        _ => String::new(),
    };
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > BODY_MAX { line.chars().take(BODY_MAX - 1).collect::<String>() + "…" } else { line }
}

/// The last alerts and the sessions Claude is working in. Every change (a new alert, a session
/// starting or stopping work) takes the next number, so a poller waits for "anything after N".
pub struct Log {
    next: u64,
    items: VecDeque<Alert>,
    working: Vec<String>,
}

impl Default for Log {
    fn default() -> Log {
        Log { next: 1, items: VecDeque::new(), working: Vec::new() }
    }
}

impl Log {
    pub fn push(&mut self, mut a: Alert) {
        a.id = self.next;
        self.next += 1;
        self.items.push_back(a);
        if self.items.len() > KEEP {
            self.items.pop_front();
        }
    }

    /// Records the sessions Claude is working in; true if they changed.
    pub fn set_working(&mut self, keys: Vec<String>) -> bool {
        if keys == self.working {
            return false;
        }
        self.working = keys;
        self.next += 1;
        true
    }

    pub fn working(&self) -> &[String] {
        &self.working
    }

    /// Number of the newest change (0: none yet).
    pub fn last_id(&self) -> u64 {
        self.next - 1
    }

    pub fn after(&self, id: u64) -> Vec<Alert> {
        self.items.iter().filter(|a| a.id > id).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000_000;

    fn list(mac_input: u64, sessions: &[(u64, &str)]) -> String {
        let mut out = format!("daemon\t1\t5\t{mac_input}\n");
        for (id, claude) in sessions {
            out.push_str(&format!("session\t{id}\tname\t1\t80x24\tclaude\t/Users/me/w/proj\t9\t0\t{claude}\t{}\t0\n", 500 + id));
        }
        out
    }

    fn claude(state: &str, turn_len: u64, extra: &str) -> String {
        format!(r#"{{"state":"{state}","since":{},"turn":{},"cwd":"/Users/me/code/app"{extra}}}"#, NOW, NOW - turn_len)
    }

    #[test]
    fn nothing_for_the_first_list_then_changes_only() {
        let mut w = Watcher::default();
        assert!(w.check(&list(0, &[(1, &claude("needs", 0, ""))]), NOW).is_empty(), "already true when watching started");
        assert!(w.check(&list(0, &[(1, &claude("needs", 0, ""))]), NOW).is_empty(), "unchanged");
        assert!(w.working().is_empty());
        assert!(w.check(&list(0, &[(1, &claude("working", 0, ""))]), NOW).is_empty(), "working is not an alert");
        assert_eq!(w.working(), ["1@501"]);
        let a = w.check(&list(0, &[(1, &claude("needs", 0, r#","need":"permission","tool":"Bash","request":{"command":"rm -rf build"}"#))]), NOW);
        assert_eq!(a.len(), 1);
        assert_eq!((a[0].session, a[0].created, a[0].kind), (1, 501, "needs"));
        assert_eq!(a[0].title, "Claude needs you · app");
        assert_eq!(a[0].body, "rm -rf build");
    }

    #[test]
    fn done_only_after_a_long_enough_turn() {
        let mut w = Watcher::default();
        w.check(&list(0, &[(1, &claude("working", 0, "")), (2, &claude("working", 0, ""))]), NOW);
        let a = w.check(&list(0, &[(1, &claude("done", FINISHED_MIN - 1, "")), (2, &claude("done", FINISHED_MIN, r#","detail":"All  tests\npass.""#))]), NOW);
        assert_eq!(a.len(), 1, "{a:?}");
        assert_eq!((a[0].session, a[0].kind, a[0].body.as_str()), (2, "done", "All tests pass."));
        // done after needs (answered at the Mac, then finished) only counts after working.
        let mut w = Watcher::default();
        w.check(&list(0, &[(1, &claude("needs", 0, ""))]), NOW);
        assert!(w.check(&list(0, &[(1, &claude("done", 300, ""))]), NOW).is_empty());
    }

    #[test]
    fn quiet_while_someone_types_on_the_mac() {
        let mut w = Watcher::default();
        w.check(&list(0, &[(1, &claude("working", 0, ""))]), NOW);
        assert!(w.check(&list(NOW - 10, &[(1, &claude("error", 0, ""))]), NOW).is_empty());
        w.check(&list(0, &[(1, &claude("working", 0, ""))]), NOW);
        let a = w.check(&list(NOW - MAC_PRESENCE, &[(1, &claude("error", 0, r#","error":"rate_limit""#))]), NOW);
        assert_eq!((a[0].kind, a[0].title.as_str(), a[0].body.as_str()), ("error", "Claude stopped with an error · app", "rate_limit"));
    }

    #[test]
    fn a_reused_session_number_is_a_new_session() {
        let mut w = Watcher::default();
        w.check(&list(0, &[(1, &claude("working", 0, ""))]), NOW);
        // The old session 1 was working; a new session 1 that is done didn't finish that turn.
        let reused = list(0, &[(1, &claude("done", 300, ""))]).replace("\t501\t", "\t777\t");
        assert!(w.check(&reused, NOW).is_empty());
    }

    #[test]
    fn status_lines_and_the_log() {
        let q = claude("needs", 0, r#","need":"question","request":{"questions":[{"question":"Which DB?"}]}"#);
        let p = claude("needs", 0, r##","need":"plan","request":{"plan":"\n# Fix the login\n\nsteps"}"##);
        let lines: Vec<String> = [q, p].iter().map(|j| status_line(&json::parse(j).unwrap())).collect();
        assert_eq!(lines, ["Which DB?", "Plan: Fix the login"]);
        let long = claude("done", 60, &format!(r#","detail":"{}""#, "x".repeat(400)));
        assert_eq!(status_line(&json::parse(&long).unwrap()).chars().count(), BODY_MAX);

        let mut log = Log::default();
        assert_eq!(log.last_id(), 0);
        for _ in 0..KEEP + 3 {
            log.push(Alert { id: 0, session: 1, created: 2, kind: "done", title: "t".into(), body: "b".into() });
        }
        assert_eq!(log.last_id(), KEEP as u64 + 3);
        assert_eq!(log.after(0).len(), KEEP, "only the last ones are kept");
        assert_eq!(log.after(log.last_id() - 1).len(), 1);
        assert!(log.after(log.last_id()).is_empty());
        assert_eq!(
            log.after(log.last_id() - 1)[0].to_json(),
            format!(r#"{{"id":{},"session":1,"created":2,"kind":"done","title":"t","body":"b"}}"#, log.last_id())
        );
        // Sessions starting or stopping work count as a change, without an alert.
        let before = log.last_id();
        assert!(log.set_working(vec!["1@2".into()]) && !log.set_working(vec!["1@2".into()]));
        assert_eq!((log.last_id(), log.working()), (before + 1, &["1@2".to_string()][..]));
        assert!(log.after(before).is_empty());
        assert!(log.set_working(Vec::new()) && log.last_id() == before + 2);
    }
}
