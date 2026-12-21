//! `--json` on the commands that list or show: dined's answer printed as
//! JSON, the same JSON `dine api` prints for that request (docs/api.md).
//! One place maps each such command to its request; any other command
//! given `--json` is refused before it does anything.

use crate::{Cmd, MachineCmd};
use dine_proto::Request;

/// The request whose answer a listing or showing command prints.
pub fn request_for(cmd: &Cmd) -> Option<Request> {
    use crate::{cli_agents::AgentsCmd, cli_browser, cli_policy::CredCmd};
    use crate::{cli_connect, cli_mail::MailCmd, cli_profile, cli_schedule::ScheduleCmd};
    Some(match cmd {
        Cmd::Ls { .. } => Request::List,
        Cmd::Fleet => Request::Fleet,
        Cmd::Presets => Request::Presets,
        Cmd::Models { .. } => Request::Models,
        Cmd::Messages { agent } => Request::Messages {
            agent: agent.clone(),
        },
        Cmd::Screen { agent, lines } => Request::Screen {
            agent: agent.clone(),
            lines: *lines,
        },
        Cmd::Vitals { workspace, range } => {
            crate::cli_vitals::request(workspace, range.as_deref(), None).ok()?
        }
        Cmd::Logs { workspace } => Request::FailureLog {
            workspace: workspace.clone(),
        },
        Cmd::Audit {
            cmd: Some(crate::cli_audit::AuditCmd::Net(args)),
            ..
        } => args.request(dine::netlog::now_ms()).ok()?,
        Cmd::Audit {
            cmd: Some(crate::cli_audit::AuditCmd::Verify),
            ..
        } => Request::NetVerify,
        Cmd::Audit {
            cmd: None,
            workspace: Some(workspace),
        } => Request::SandboxAudit {
            workspace: workspace.clone(),
        },
        Cmd::Cred { cmd: CredCmd::Ls } => Request::CredList,
        Cmd::Github {
            cmd: crate::cli_github::GithubCmd::Usage,
        } => Request::GithubUsage,
        Cmd::Schedule {
            cmd: ScheduleCmd::Ls,
        } => Request::ScheduleList,
        Cmd::Agents {
            cmd: AgentsCmd::Ls | AgentsCmd::Show { .. },
        } => Request::AgentDefList,
        Cmd::Browser {
            cmd:
                Some(cli_browser::BrowserCmd::Profile {
                    cmd: cli_browser::ProfileCmd::Ls,
                }),
            ..
        } => Request::ChromeProfileList,
        Cmd::Connect {
            cmd:
                cli_connect::ConnectCmd::Client {
                    cmd: cli_connect::ClientCmd::Ls { .. },
                },
        } => Request::ConnectorList,
        Cmd::Mail { cmd: MailCmd::Show } => Request::NotifyGet,
        Cmd::Profile {
            cmd: None | Some(cli_profile::ProfileCmd::Show),
        } => Request::ProfileGet,
        Cmd::Machine {
            cmd: MachineCmd::Show,
        } => Request::MachineSettingsGet,
        _ => return None,
    })
}
