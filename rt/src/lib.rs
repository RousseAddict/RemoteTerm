//! remote-term (`rt`): a thin terminal session daemon.
//!
//! A background daemon owns the shells (one PTY per session) and mirrors each screen into a
//! `vt100` model. Clients (a terminal window running `rt shell`, later a phone or a browser)
//! attach over a Unix socket: they get a snapshot of the current screen, then the live stream.

pub mod client;
pub mod daemon;
pub mod paths;
pub mod proto;
pub mod pty;
pub mod term;

use std::sync::{Mutex, MutexGuard};

/// Lock a mutex, recovering from poisoning: a panicking thread must not take every session down.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
