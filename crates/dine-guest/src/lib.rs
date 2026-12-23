//! Helper that runs inside each sandbox. It holds no secrets and no
//! authority: dined treats everything it says as untrusted input.

pub mod answer;
pub mod bridge;
mod bundle;
pub mod claude;
pub mod cli;
pub mod dns;
pub mod gemini;
pub mod git;
pub mod guide;
pub mod health;
mod history;
mod modes;
pub mod plugins;
pub mod ports;
pub mod profile;
pub mod prompt;
pub mod prompt_log;
pub mod screen;
pub mod services;
pub mod session;
pub mod ssh;
pub mod status;
pub mod turn_end;
pub mod uplink;

use std::path::PathBuf;

/// Directory that holds session sockets. `/run/dine` in a sandbox.
pub fn run_dir() -> PathBuf {
    std::env::var_os("DINE_RUN")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/run/dine".into())
}

/// Session ids become socket file names, so they are restricted.
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        && !id.starts_with('.')
}
