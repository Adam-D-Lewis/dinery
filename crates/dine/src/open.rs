//! `dine open`: a local port that forwards to a port inside a sandbox, so a
//! desktop browser opens the preview on its own origin with WebSockets and
//! cookies intact.
//!
//! Every local user can connect to a 127.0.0.1 port, so the port is behind
//! the home network previews' gate (`lan::LanGate`): the browser `dine
//! open` starts gets a one-time link that becomes an HttpOnly cookie, and
//! a connection without it, or naming any host but this address, reaches
//! nothing.

use crate::client::Client;
use crate::lan::LanGate;
use dine_proto::{Request, Response, WorkspaceId};
use std::path::Path;
use std::sync::Arc;
use tokio::net::TcpListener;

pub async fn forward(
    socket: &Path,
    workspace: WorkspaceId,
    port: u16,
    browser: bool,
) -> anyhow::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let here = format!("127.0.0.1:{}", listener.local_addr()?.port());
    let gate = Arc::new(LanGate::new(here.clone()));
    let url = format!("http://{here}/__dine/lan?t={}", gate.issue(None));
    println!("{workspace}:{port} is at {url}  (opens once; Ctrl-C stops it)");
    if browser {
        // A command line is readable by every local user: the browser gets
        // the link from a page only this user can read.
        let page = link_page(&url)?;
        for opener in ["xdg-open", "open"] {
            if std::process::Command::new(opener)
                .arg(&page)
                .spawn()
                .is_ok()
            {
                break;
            }
        }
        // Gone once the link has had time to open (it works once anyway).
        let dir = page.parent().map(Path::to_owned);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(120)).await;
            if let Some(d) = dir {
                let _ = std::fs::remove_dir_all(d);
            }
        });
    }
    loop {
        let tcp = match listener.accept().await {
            Ok((c, _)) => c,
            Err(e) => {
                crate::accept::after_error("dine open", &e).await;
                continue;
            }
        };
        let (socket, workspace) = (socket.to_owned(), workspace.clone());
        let connect = move || {
            let (socket, workspace) = (socket.clone(), workspace.clone());
            async move {
                let c = Client::connect(&socket)
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                match c.request_then(&Request::Tunnel { workspace, port }).await {
                    Ok((Response::Ok, stream)) => Ok(stream),
                    Ok((Response::Error { message }, _)) => Err(message),
                    Ok((other, _)) => Err(format!("unexpected reply {other:?}")),
                    Err(e) => Err(format!("{e:#}")),
                }
            }
        };
        tokio::spawn(gate.clone().serve(tcp, connect));
    }
}

/// A page that sends the browser on to `url`, in a new folder only this
/// user may open (0700, the page 0600). Its path says nothing of the link.
pub fn link_page(url: &str) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let dir = std::env::temp_dir().join(format!("dine-open-{}", crate::lan::random_hex(8)));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let page = dir.join("open.html");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&page)?;
    write!(
        f,
        "<!doctype html><meta http-equiv=\"refresh\" content=\"0;url={url}\"><a href=\"{url}\">Open the preview</a>"
    )?;
    Ok(page)
}
