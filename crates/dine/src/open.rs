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
        for opener in ["xdg-open", "open"] {
            if std::process::Command::new(opener).arg(&url).spawn().is_ok() {
                break;
            }
        }
    }
    loop {
        let (tcp, _) = listener.accept().await?;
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
