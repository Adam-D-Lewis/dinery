//! `dine pull WS [PROJECT]`: a sandbox's work and conversation, brought to
//! this computer. dined packs them (`work_pack`, `dine::work_pack`); the
//! pack is a shell script, run here in the clone, so the app's download
//! and this command do the same.

use dine::client::Client;
use dine::paths::Paths;
use dine_proto::{Request, Response, WorkspaceId};
use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

/// Fetches the pack and runs it with `args`, or saves it to `save`.
/// With `no_session`, the pack holds the code only: dined does not read
/// the sandbox's conversation. The exit code of the pack.
pub async fn pull(
    paths: &Paths,
    workspace: WorkspaceId,
    project: Option<String>,
    no_session: bool,
    args: Vec<OsString>,
    save: Option<PathBuf>,
) -> anyhow::Result<u8> {
    let file = match &save {
        Some(f) => f.clone(),
        None => {
            std::env::temp_dir().join(format!("dine-resume-{workspace}-{}.sh", std::process::id()))
        }
    };
    // What the clone here has, which the pack can leave out.
    let haves = std::process::Command::new("sh")
        .args(["-c", dine::work_pack::HAVES])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    // Whole or not at all: the pack goes to a file beside `file` first.
    anyhow::ensure!(
        !file.exists(),
        "{} already exists: name a new file",
        file.display()
    );
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let part = file.with_file_name(format!(".{name}.{}.partial", std::process::id()));
    let fetched = fetch(paths, &workspace, project, no_session, haves, &part)
        .await
        .and_then(|()| Ok(std::fs::rename(&part, &file)?));
    if let Err(e) = fetched {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    if save.is_some() {
        println!(
            "Saved. In your clone of the project, run:  sh {}",
            file.display()
        );
        return Ok(0);
    }
    let status = std::process::Command::new("sh")
        .arg(&file)
        .args(args)
        .status();
    let _ = std::fs::remove_file(&file);
    Ok(status?.code().map_or(1, |c| c.clamp(0, 255) as u8))
}

async fn fetch(
    paths: &Paths,
    workspace: &WorkspaceId,
    project: Option<String>,
    no_session: bool,
    haves: Vec<String>,
    file: &std::path::Path,
) -> anyhow::Result<()> {
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(file)
        .map_err(|e| anyhow::anyhow!("{}: {e}", file.display()))?;
    // In one go; a machine whose dine predates that answers in pieces.
    let req = Request::WorkPackStream {
        workspace: workspace.clone(),
        project: project.clone(),
        haves: haves.clone(),
        no_session,
    };
    match Client::connect(&paths.socket)
        .await?
        .request_then(&req)
        .await?
    {
        (Response::PackStream { size }, s) => {
            use tokio::io::AsyncReadExt;
            let mut s = s.take(size);
            let mut buf = vec![0u8; 256 * 1024];
            let mut got = 0u64;
            loop {
                match s.read(&mut buf).await? {
                    0 => break,
                    n => {
                        out.write_all(&buf[..n])?;
                        got += n as u64;
                    }
                }
            }
            anyhow::ensure!(got == size, "the pack stopped at {got} of {size} bytes");
            out.flush()?;
            return Ok(());
        }
        (Response::Error { message }, _) if !message.contains("does not know the request") => {
            anyhow::bail!(message)
        }
        (Response::Error { .. }, _) => {}
        (other, _) => anyhow::bail!("unexpected reply {other:?}"),
    }
    let mut offset = 0u64;
    loop {
        let req = Request::WorkPack {
            workspace: workspace.clone(),
            project: project.clone(),
            offset,
            haves: Some(haves.clone()),
        };
        match Client::connect(&paths.socket).await?.request(&req).await? {
            Response::ProfileBlob { data, size } => {
                let piece = data_encoding::BASE64.decode(data.as_bytes())?;
                anyhow::ensure!(
                    !piece.is_empty() || offset >= size,
                    "the pack stopped at {offset} of {size} bytes"
                );
                out.write_all(&piece)?;
                offset += piece.len() as u64;
                if offset >= size {
                    break;
                }
            }
            Response::Error { message } => anyhow::bail!(message),
            other => anyhow::bail!("unexpected reply {other:?}"),
        }
    }
    out.flush()?;
    Ok(())
}
