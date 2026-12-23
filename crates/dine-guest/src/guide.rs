//! The guides every agent gets: skills for Claude Code, Codex and Pi,
//! written into the agent's home at each boot: delegation (`dine new`),
//! telling the owner (`dine notify`), publishing documents for them
//! (`dine artifact publish`), phone calls on their behalf (`dine call`),
//! email they approve (`dine mail send`) and
//! how the owner opens what they serve on a port (previews).

use std::io;
use std::path::Path;

/// Each guide, by skill name.
pub const GUIDES: [(&str, &str); 9] = [
    (ORCHESTRATE, include_str!("orchestrate-guide.md")),
    ("dine-delegate", include_str!("delegate-guide.md")),
    ("dine-notify", include_str!("notify-guide.md")),
    ("dine-artifact", include_str!("artifact-guide.md")),
    ("dine-call", include_str!("call-guide.md")),
    (MAIL, include_str!("mail-guide.md")),
    (SLACK, include_str!("slack-guide.md")),
    (SMS, include_str!("sms-guide.md")),
    (PREVIEW, include_str!("preview-guide.md")),
];

/// The previews guide: every agent gets it, filled in for its sandbox.
const PREVIEW: &str = "dine-preview";

/// Where this sandbox's pages open, as dined says: the sandbox id and the
/// machine's preview domain, or neither.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Previews {
    pub sandbox: String,
    pub domain: String,
}

impl Previews {
    /// Checks what dined passed: an 8-character sandbox id and a DNS name,
    /// so nothing else can land in the guide.
    pub fn new(sandbox: &str, domain: &str) -> Option<Previews> {
        let id_ok = sandbox.len() == 8
            && sandbox
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        let labels: Vec<&str> = domain.split('.').collect();
        let domain_ok = labels.len() >= 2
            && labels.iter().all(|l| {
                !l.is_empty()
                    && l.len() <= 63
                    && !l.starts_with('-')
                    && !l.ends_with('-')
                    && l.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            });
        (id_ok && domain_ok).then(|| Previews {
            sandbox: sandbox.into(),
            domain: domain.into(),
        })
    }
}

/// The previews guide for this sandbox.
fn preview_guide(body: &str, previews: Option<&Previews>) -> String {
    let open = match previews {
        Some(p) => format!(
            "The user opens port N in their own browser at `https://<port>-{id}.{d}/`: port 3000 is `https://3000-{id}.{d}/`. Give them that address: it opens for them directly, in a browser signed in to the dine web app, after one tap on Open preview (it asks them to sign in first if not). Anyone not allowed to see this sandbox gets a refusal page. They can also tap the port under your agent in the dine app.",
            id = p.sandbox,
            d = p.domain
        ),
        None => "The user opens it from the Ports panel under your agent in the dine app: tapping a port opens the page in their browser. Tell them which port to tap.".to_owned(),
    };
    body.replace("{{OPEN}}", &open)
}

/// Where each agent looks for skills, under `$HOME`: Claude Code, Codex,
/// and the Agent Skills place Pi reads.
const PLACES: [&str; 3] = [".claude/skills", ".codex/skills", ".agents/skills"];

/// The guide only a sandbox allowed to start agents gets.
const DELEGATE: &str = "dine-delegate";
/// The guide only a sandbox allowed to notify its owner gets.
const NOTIFY: &str = "dine-notify";
/// Phone calls: never in a bare sandbox, which may not ask for them.
const CALL: &str = "dine-call";
/// Email sent after the owner approves it: never in a bare sandbox either.
const MAIL: &str = "dine-mail";
/// Slack messages sent after the owner approves them: the same.
const SLACK: &str = "dine-slack";
/// Texts sent after the owner approves them: the same.
const SMS: &str = "dine-sms";
/// Only for the owner's orchestrator (docs/design/orchestrator.md).
const ORCHESTRATE: &str = "dine-orchestrate";

/// Writes the guides into `home`, replacing older copies. Without
/// `delegate` the delegation guide is left out, and removed if an earlier
/// boot wrote it: the sandbox's owner did not allow its agents to start
/// agents. Without `notify`, the same for the notification guide (a bare
/// sandbox not granted it).
/// `previews` fills in the previews guide (`None`: the machine has no
/// preview domain).
pub fn install(
    home: &Path,
    delegate: bool,
    notify: bool,
    orchestrator: bool,
    previews: Option<&Previews>,
) -> io::Result<()> {
    for place in PLACES {
        for (name, body) in GUIDES {
            let dest = home.join(place).join(name).join("SKILL.md");
            if (name == DELEGATE && !delegate)
                || ((name == NOTIFY
                    || name == CALL
                    || name == MAIL
                    || name == SLACK
                    || name == SMS)
                    && !notify)
                || (name == ORCHESTRATE && !orchestrator)
            {
                match std::fs::remove_file(&dest) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                    _ => {}
                }
                let _ = std::fs::remove_dir(dest.parent().expect("has a parent"));
                continue;
            }
            std::fs::create_dir_all(dest.parent().expect("has a parent"))?;
            let tmp = dest.with_extension("dine-tmp");
            match name {
                PREVIEW => std::fs::write(&tmp, preview_guide(body, previews))?,
                _ => std::fs::write(&tmp, body)?,
            }
            std::fs::rename(&tmp, &dest)?;
        }
    }
    Ok(())
}
