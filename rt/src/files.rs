//! The files of a session's folder, for the iPhone app's file browser (`GET /files/…` lists a
//! folder, `GET /file/…` sends a file; see `remote.rs`).
//!
//! - The folder is the session's: where its shell is now, else Claude's folder, else where the
//!   session started (`session_root`). The app only sends paths relative to it, and nothing
//!   outside it is listed or sent: `..` is refused and every path is resolved (symbolic links
//!   included) before it is checked to be inside.
//! - Only folders and regular files: a pipe or a device could block the server or never end.
use crate::pty;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// A folder lists at most this many entries (the most recent ones): `node_modules` stays usable.
pub const MAX_ENTRIES: usize = 1000;

/// The session folder: the shell's current folder (it follows `cd`), else Claude's (a daemon
/// older than the shell's pid in `LIST`), else the folder the session started in, else home (a
/// session whose folder is gone started there).
pub fn session_root(shell_pid: Option<i32>, claude_cwd: &str, started_in: &str, home: &str) -> Option<PathBuf> {
    let live = shell_pid.and_then(pty::proc_cwd);
    [live, Some(PathBuf::from(claude_cwd)), Some(PathBuf::from(started_in)), Some(PathBuf::from(home))]
        .into_iter()
        .flatten()
        .filter(|p| p.is_absolute())
        .find_map(|p| p.canonicalize().ok().filter(|p| p.is_dir()))
}

/// Decode `%XX` escapes (and nothing else: `+` stays a plus). None if an escape is malformed or
/// the result isn't UTF-8.
pub fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `rel` (already decoded, `/`-separated) inside `root`, resolved. Err: what to tell the app.
pub fn resolve(root: &Path, rel: &str) -> Result<PathBuf, &'static str> {
    let root = root.canonicalize().map_err(|_| "This session's folder is gone.")?;
    let mut path = root.clone();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err("Only what is inside the session's folder can be opened."),
            _ if part.contains('\0') => return Err("That name isn't valid."),
            _ => path.push(part),
        }
    }
    let path = path.canonicalize().map_err(|_| "It isn't there anymore: pull down to refresh.")?;
    if !path.starts_with(&root) {
        return Err("It leads outside the session's folder.");
    }
    Ok(path)
}

pub struct Entry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    /// Last change, Unix time.
    pub mtime: u64,
}

/// The folders and regular files in `dir` (hidden ones too: the app filters), at most
/// `MAX_ENTRIES` of them, the most recent first when there are more; and how many there are.
/// Symbolic links count as what they point to, and are left out when that is outside `root`.
pub fn list(dir: &Path, root: &Path) -> io::Result<(Vec<Entry>, usize)> {
    let mut entries = Vec::new();
    for e in fs::read_dir(dir)?.flatten() {
        let Ok(name) = e.file_name().into_string() else { continue };
        let path = e.path();
        if e.file_type().is_ok_and(|t| t.is_symlink()) && !path.canonicalize().is_ok_and(|p| p.starts_with(root)) {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else { continue };
        if !meta.is_dir() && !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
        entries.push(Entry { name, dir: meta.is_dir(), size: if meta.is_dir() { 0 } else { meta.len() }, mtime });
    }
    let total = entries.len();
    if total > MAX_ENTRIES {
        entries.sort_by(|a, b| b.mtime.cmp(&a.mtime).then_with(|| a.name.cmp(&b.name)));
        entries.truncate(MAX_ENTRIES);
    }
    Ok((entries, total))
}

/// Open a file to send it: a regular file only, and its size. Opened without blocking, so a
/// pipe swapped in after `resolve` can't hang the server.
pub fn open(path: &Path) -> Result<(File, u64), &'static str> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| "This file can't be read on the Mac.")?;
    let meta = file.metadata().map_err(|_| "This file can't be read on the Mac.")?;
    if meta.is_dir() {
        return Err("That's a folder.");
    }
    if !meta.is_file() {
        return Err("Only files can be downloaded.");
    }
    Ok((file, meta.len()))
}

/// `~/…` for a path under home (home taken as given or resolved: `/var` is `/private/var`).
pub fn shown(path: &Path, home: &str) -> String {
    if !home.is_empty() {
        let resolved = Path::new(home).canonicalize().ok();
        for h in [Some(PathBuf::from(home)), resolved].into_iter().flatten() {
            if let Ok(rest) = path.strip_prefix(&h) {
                return if rest.as_os_str().is_empty() { "~".into() } else { format!("~/{}", rest.display()) };
            }
        }
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    struct Dir(PathBuf);
    impl Dir {
        fn new(tag: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("rt-files-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Dir(d.canonicalize().unwrap())
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn percent_escapes() {
        assert_eq!(percent_decode("a%20b%2Fc+d").as_deref(), Some("a b/c+d"));
        assert_eq!(percent_decode("caf%C3%A9").as_deref(), Some("café"));
        assert_eq!(percent_decode("%2E%2E"), Some("..".into()));
        for bad in ["%", "%2", "%zz", "%FF"] {
            assert_eq!(percent_decode(bad), None, "{bad}");
        }
    }

    #[test]
    fn paths_stay_inside_the_folder() {
        let tmp = Dir::new("resolve");
        let root = tmp.0.join("proj");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(tmp.0.join("secret"), "no").unwrap();
        std::os::unix::fs::symlink(tmp.0.join("secret"), root.join("out")).unwrap();
        std::os::unix::fs::symlink(root.join("src/main.rs"), root.join("in")).unwrap();

        assert_eq!(resolve(&root, "").unwrap(), root);
        assert_eq!(resolve(&root, "/src//./main.rs").unwrap(), root.join("src/main.rs"));
        assert_eq!(resolve(&root, "in").unwrap(), root.join("src/main.rs"));
        assert!(resolve(&root, "../secret").unwrap_err().contains("inside"));
        assert!(resolve(&root, "src/../../secret").unwrap_err().contains("inside"));
        assert!(resolve(&root, "out").unwrap_err().contains("outside"));
        assert!(resolve(&root, "nope").unwrap_err().contains("isn't there"));
        assert!(resolve(&root, "a\0b").is_err());
        assert!(resolve(&tmp.0.join("gone"), "").unwrap_err().contains("gone"));
    }

    #[test]
    fn listings_keep_files_and_folders_inside() {
        let tmp = Dir::new("list");
        let root = tmp.0.join("proj");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("a.txt"), "hello").unwrap();
        fs::write(root.join(".env"), "X=1").unwrap();
        fs::write(tmp.0.join("secret"), "no").unwrap();
        std::os::unix::fs::symlink(tmp.0.join("secret"), root.join("out")).unwrap();
        std::os::unix::fs::symlink(root.join("a.txt"), root.join("in")).unwrap();
        std::os::unix::fs::symlink(root.join("missing"), root.join("broken")).unwrap();
        let fifo = std::ffi::CString::new(root.join("pipe").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);

        let (entries, total) = list(&root, &root).unwrap();
        let mut names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        names.sort();
        assert_eq!(names, [".env", "a.txt", "in", "src"]);
        assert_eq!(total, 4);
        let a = entries.iter().find(|e| e.name == "a.txt").unwrap();
        assert!(!a.dir && a.size == 5 && a.mtime > 1_600_000_000);
        assert!(entries.iter().find(|e| e.name == "src").unwrap().dir);

        assert_eq!(open(&root.join("a.txt")).unwrap().1, 5);
        assert!(open(&root.join("src")).unwrap_err().contains("folder"));
        assert!(open(&root.join("pipe")).unwrap_err().contains("Only files"), "a pipe never blocks");
    }

    #[test]
    fn big_folders_keep_the_most_recent() {
        let tmp = Dir::new("big");
        for i in 0..MAX_ENTRIES + 5 {
            fs::write(tmp.0.join(format!("f{i:04}")), "").unwrap();
        }
        let newest = tmp.0.join("f0003");
        File::options().write(true).open(&newest).unwrap().set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60)).unwrap();
        let (entries, total) = list(&tmp.0, &tmp.0).unwrap();
        assert_eq!((entries.len(), total), (MAX_ENTRIES, MAX_ENTRIES + 5));
        assert_eq!(entries[0].name, "f0003");
    }

    #[test]
    fn the_session_folder_follows_the_shell_then_claude_then_the_start() {
        let tmp = Dir::new("root");
        let (a, b) = (tmp.0.join("a"), tmp.0.join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let home = tmp.0.to_string_lossy().into_owned();
        let me = std::process::id() as i32;
        let here = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(session_root(Some(me), "", "", &home).unwrap(), here, "this process's own folder");
        assert_eq!(session_root(None, a.to_str().unwrap(), b.to_str().unwrap(), &home).unwrap(), a);
        assert_eq!(session_root(None, "", b.to_str().unwrap(), &home).unwrap(), b);
        assert_eq!(session_root(None, "relative", "/gone/away", &home).unwrap(), tmp.0, "home last");
        assert_eq!(session_root(Some(i32::MAX), "", b.to_str().unwrap(), &home).unwrap(), b, "no such process");
    }

    #[test]
    fn shown_paths_start_with_a_tilde_under_home() {
        let tmp = Dir::new("shown");
        let home = tmp.0.to_string_lossy().into_owned();
        assert_eq!(shown(&tmp.0.join("p/src"), &home), "~/p/src");
        assert_eq!(shown(&tmp.0, &home), "~");
        assert_eq!(shown(Path::new("/etc"), &home), "/etc");
    }
}
