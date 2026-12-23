//! `dine approvals`: what agents asked to do with a credential granted
//! with approval (`dine cred grant --ask`), and the owner's answer, as
//! the app's Approvals page gives it.

use clap::Subcommand;
use dine::client::Client;
use dine::paths::Paths;
use dine_proto::approvals::{Action, Approval};
use dine_proto::{Request, Response};

#[derive(Subcommand)]
pub enum ApprovalsCmd {
    /// What agents asked to do on this machine, newest first.
    Ls,
    /// One in full: exactly what would be done.
    Show { id: String },
    /// Do it now, as shown.
    Approve { id: String },
    /// Do not do it.
    Decline { id: String },
}

pub async fn run(paths: &Paths, cmd: Option<ApprovalsCmd>) -> anyhow::Result<()> {
    let (req, show) = match cmd.unwrap_or(ApprovalsCmd::Ls) {
        ApprovalsCmd::Ls => (Request::ApprovalList, None),
        ApprovalsCmd::Show { id } => (Request::ApprovalList, Some(id)),
        ApprovalsCmd::Approve { id } => (Request::ApprovalDecide { id, approve: true }, None),
        ApprovalsCmd::Decline { id } => (Request::ApprovalDecide { id, approve: false }, None),
    };
    match Client::connect(&paths.socket).await?.request(&req).await? {
        Response::Approvals { approvals } => match show {
            Some(id) => match approvals.iter().find(|a| a.id == id) {
                Some(a) => full(a),
                None => anyhow::bail!("no such action"),
            },
            None if approvals.is_empty() => println!("No agent asked for anything."),
            None => {
                for a in &approvals {
                    println!(
                        "{}  {:<17}  {}  {}",
                        a.id,
                        a.state.word(),
                        a.agent_title,
                        a.action.title()
                    );
                }
            }
        },
        Response::Approval { approval } => {
            println!("{}: {}", approval.id, approval.state.word());
        }
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    }
    Ok(())
}

fn full(a: &Approval) {
    println!("{}  {}", a.id, a.state.word());
    println!("asked by {} ({})", a.agent_title, a.workspace);
    match &a.action {
        Action::MailSend(m) => {
            println!("from:    {} ({})", a.account, a.credential);
            println!("to:      {}", m.to.join(", "));
            if !m.cc.is_empty() {
                println!("cc:      {}", m.cc.join(", "));
            }
            println!("subject: {}", m.subject);
            println!();
            println!("{}", m.body);
        }
        Action::SmsSend(m) => {
            println!("from:    {} ({})", a.account, a.credential);
            println!("to:      {}", m.to);
            println!();
            println!("{}", m.text);
        }
        Action::SlackPost(m) => {
            println!("as:      {} ({})", a.account, a.credential);
            println!("channel: {}", m.channel);
            println!();
            println!("{}", m.text);
        }
    }
    if let Some(r) = &a.result {
        println!("done: {r}");
    }
    if let Some(e) = &a.error {
        println!("failed: {e}");
    }
}
