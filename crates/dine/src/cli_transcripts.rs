//! `dine transcript`: agents' conversations, kept on the control plane
//! after their sandboxes are deleted (docs/design/transcripts.md).

use clap::Subcommand;
use data_encoding::BASE64;
use dine::client::Client;
use dine::paths::Paths;
use dine_proto::transcripts::{Entry, Transcript};
use dine_proto::{Request, Response, WorkspaceId};
use std::io::Write;

#[derive(Subcommand)]
pub enum TranscriptCmd {
    /// Transcripts, newest first; with TEXT, those holding each of its
    /// words (in titles, repositories, prompts, messages, final reports).
    Ls { text: Vec<String> },
    /// A transcript as Markdown: prompts, replies, tool calls, messages.
    Show {
        workspace: WorkspaceId,
        /// Only this agent's conversation.
        #[arg(long)]
        agent: Option<u32>,
    },
    /// Writes a transcript to FILE (or standard output): Markdown, or with
    /// `--raw` each harness log as it was captured, one after another.
    Export {
        workspace: WorkspaceId,
        #[arg(long)]
        raw: bool,
        #[arg(short = 'o', long = "output")]
        output: Option<std::path::PathBuf>,
    },
    /// Deletes a transcript for good. Its sandbox, if any, stays.
    Rm { workspace: WorkspaceId },
}

async fn ask(paths: &Paths, req: Request) -> anyhow::Result<Response> {
    match Client::connect(&paths.socket).await?.request(&req).await? {
        Response::Error { message } => anyhow::bail!(message),
        r => Ok(r),
    }
}

async fn get(paths: &Paths, workspace: &WorkspaceId) -> anyhow::Result<Transcript> {
    match ask(
        paths,
        Request::TranscriptGet {
            workspace: workspace.clone(),
        },
    )
    .await?
    {
        Response::Transcript { transcript } => Ok(transcript),
        other => anyhow::bail!("unexpected reply {other:?}"),
    }
}

/// One log whole, read in pieces.
async fn read(paths: &Paths, workspace: &WorkspaceId, name: &str) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let req = Request::TranscriptRead {
            workspace: workspace.clone(),
            name: name.to_owned(),
            offset: out.len() as u64,
        };
        match ask(paths, req).await? {
            Response::TranscriptBytes { data, size } => {
                let piece = BASE64.decode(data.as_bytes())?;
                let done = piece.is_empty();
                out.extend(piece);
                if out.len() as u64 >= size || done {
                    return Ok(out);
                }
            }
            other => anyhow::bail!("unexpected reply {other:?}"),
        }
    }
}

fn date(ms: u64) -> String {
    jiff::Timestamp::from_millisecond(ms as i64)
        .map(|t| t.strftime("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

async fn markdown(paths: &Paths, t: &Transcript, only: Option<u32>) -> anyhow::Result<String> {
    let mut chats = Vec::new();
    for a in &t.meta.agents {
        if only.is_some_and(|o| o != a.index) {
            continue;
        }
        let name = format!("{}/chat.jsonl", a.index);
        if !t.logs.iter().any(|l| l.name == name) {
            continue;
        }
        let bytes = read(paths, &t.meta.workspace, &name).await?;
        let entries: Vec<Entry> = bytes
            .split(|&b| b == b'\n')
            .filter_map(|l| serde_json::from_slice(l).ok())
            .collect();
        chats.push((a.index, entries));
    }
    let mut t = t.clone();
    if let Some(o) = only {
        t.meta.agents.retain(|a| a.index == o);
    }
    Ok(dine_proto::transcripts::markdown(&t, &chats))
}

pub async fn run(paths: &Paths, cmd: TranscriptCmd) -> anyhow::Result<()> {
    match cmd {
        TranscriptCmd::Ls { text } => {
            let query = (!text.is_empty()).then(|| text.join(" "));
            // Page after page, until the last.
            let (mut transcripts, mut before) = (Vec::new(), None);
            loop {
                let req = Request::TranscriptList {
                    query: query.clone(),
                    before: before.take(),
                };
                let Response::Transcripts {
                    transcripts: page,
                    more,
                } = ask(paths, req).await?
                else {
                    anyhow::bail!("unexpected reply");
                };
                before = page
                    .last()
                    .map(|t: &Transcript| (t.updated_ms, t.meta.workspace.clone()));
                transcripts.extend(page);
                if !more || before.is_none() {
                    break;
                }
            }
            if transcripts.is_empty() {
                println!("no transcripts");
            }
            for t in transcripts {
                let m = &t.meta;
                let harness: Vec<&str> = m.agents.iter().map(|a| a.harness.as_str()).collect();
                let repo = m
                    .projects
                    .iter()
                    .find_map(|p| p.repo.clone())
                    .unwrap_or_default();
                let state = match t.deleted_ms {
                    Some(d) => format!("deleted {}", date(d)),
                    None => format!("updated {}", date(t.updated_ms)),
                };
                println!(
                    "{}  {}  {}  {}  {}  {}",
                    m.workspace,
                    m.name,
                    harness.join(","),
                    m.machine_name,
                    repo,
                    state
                );
            }
        }
        TranscriptCmd::Show { workspace, agent } => {
            let t = get(paths, &workspace).await?;
            print!("{}", markdown(paths, &t, agent).await?);
        }
        TranscriptCmd::Export {
            workspace,
            raw,
            output,
        } => {
            let t = get(paths, &workspace).await?;
            let bytes = match raw {
                false => markdown(paths, &t, None).await?.into_bytes(),
                true => {
                    let mut all = Vec::new();
                    for l in t.logs.iter().filter(|l| !l.name.ends_with("/chat.jsonl")) {
                        all.extend(read(paths, &workspace, &l.name).await?);
                    }
                    all
                }
            };
            match output {
                Some(path) => std::fs::write(&path, bytes)?,
                None => std::io::stdout().write_all(&bytes)?,
            }
        }
        TranscriptCmd::Rm { workspace } => {
            match ask(paths, Request::TranscriptDelete { workspace }).await? {
                Response::Ok => {}
                other => anyhow::bail!("unexpected reply {other:?}"),
            }
        }
    }
    Ok(())
}
