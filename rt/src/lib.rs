//! remote-term (`rt`): a thin terminal session daemon.
//!
//! A background daemon owns the shells (one PTY per session) and mirrors each screen into a
//! `vt100` model. Clients (a terminal window running `rt shell`, or a phone/browser through the
//! remote server) attach over a Unix socket: they get a snapshot of the current screen, then the
//! live stream.

pub mod agent;
pub mod alerts;
pub mod claude;
pub mod client;
pub mod daemon;
pub mod files;
pub mod json;
pub mod paths;
pub mod proto;
pub mod pty;
pub mod remote;
pub mod term;
pub mod transcript;
pub mod ws;

use std::sync::{Mutex, MutexGuard};

/// Lock a mutex, recovering from poisoning: a panicking thread must not take every session down.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
