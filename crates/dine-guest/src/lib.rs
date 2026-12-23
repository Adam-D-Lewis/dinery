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

/// A Unix socket at `path`, listening and private (0600) before it is
/// there: made under another name and moved into place. Before, a socket
/// appeared at bind, a moment before it listened and was made private, and
/// a client that found it then was refused ("Connection refused").
pub fn listen_private(path: &std::path::Path) -> std::io::Result<std::os::unix::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("sock");
    let made = path.with_file_name(format!(".{name}.{}", std::process::id()));
    let _ = std::fs::remove_file(&made);
    let l = std::os::unix::net::UnixListener::bind(&made)?;
    std::fs::set_permissions(&made, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&made, path)?;
    Ok(l)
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
