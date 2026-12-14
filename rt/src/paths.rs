//! Everything rt stores lives in one directory (default `~/.rt`, override with `RT_DIR`),
//! so turning it off or uninstalling is just a matter of removing files there.
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Paths {
    pub dir: PathBuf,
}

impl Paths {
    pub fn from_env() -> Paths {
        let dir = match std::env::var_os("RT_DIR") {
            Some(d) if !d.is_empty() => PathBuf::from(d),
            _ => std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp"))
                .join(".rt"),
        };
        Paths { dir }
    }

    pub fn new(dir: impl Into<PathBuf>) -> Paths {
        Paths { dir: dir.into() }
    }

    /// Create the directory, private to the user (the socket inside gives shell access).
    pub fn ensure(&self) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))
    }

    pub fn socket(&self) -> PathBuf {
        self.dir.join("daemon.sock")
    }
    pub fn lock(&self) -> PathBuf {
        self.dir.join("daemon.lock")
    }
    pub fn log(&self) -> PathBuf {
        self.dir.join("daemon.log")
    }
    /// Local toggle: when this file exists, `rt shell` runs new windows inside rt.
    pub fn enabled_flag(&self) -> PathBuf {
        self.dir.join("enabled")
    }
    pub fn installed_bin(&self) -> PathBuf {
        self.dir.join("bin").join("rt")
    }
    /// Held by the remote-access server while it runs (`rt remote on`).
    pub fn remote_lock(&self) -> PathBuf {
        self.dir.join("remote.lock")
    }
    /// Written by the running remote server: pid, port, URLs, connected devices.
    pub fn remote_state(&self) -> PathBuf {
        self.dir.join("remote.state")
    }
    pub fn remote_log(&self) -> PathBuf {
        self.dir.join("remote.log")
    }
    /// Paired devices (one per line: token, creation time, name). Private (0600).
    pub fn remote_devices(&self) -> PathBuf {
        self.dir.join("remote.devices")
    }
    /// The current one-time pairing code and its expiry.
    pub fn remote_pair(&self) -> PathBuf {
        self.dir.join("remote.pair")
    }
    /// Auto-off time (`rt remote on --for`), as a Unix timestamp.
    pub fn remote_until(&self) -> PathBuf {
        self.dir.join("remote.until")
    }
    /// The session order arranged on a device (one `ID@CREATED` per line); none: by status.
    pub fn remote_order(&self) -> PathBuf {
        self.dir.join("remote.order")
    }
    /// Photos sent from a phone for Claude to look at (deleted after 7 days).
    pub fn uploads(&self) -> PathBuf {
        self.dir.join("uploads")
    }
    /// What paired devices did: answers, messages, stops (one line each).
    pub fn audit_log(&self) -> PathBuf {
        self.dir.join("audit.log")
    }
    pub fn is_enabled(&self) -> bool {
        self.enabled_flag().exists()
    }
}
