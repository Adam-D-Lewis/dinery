//! What starting a custom agent asks for: exactly its definition's
//! settings, with only the prompt the starter's. Every start (New agent,
//! `dine agents start`, a schedule) goes through `launch`, so there is one
//! place that decides what a definition's sandbox gets.

use dine_proto::agents::AgentDef;
use dine_proto::schedule::Size;
use dine_proto::{AgentSpec, Network, ProjectSource};

/// A new sandbox for a custom agent, as `new_workspace` takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub projects: Vec<ProjectSource>,
    pub spec: AgentSpec,
    /// Exactly these, never the machine's defaults (an empty list grants none).
    pub credentials: Vec<String>,
    pub network: Network,
    pub size: Option<Size>,
    pub model: Option<String>,
    pub instructions: Option<String>,
    /// Its agents may not start other agents.
    pub no_delegate: bool,
    /// A bare sandbox.
    pub bare: Option<dine_proto::bare::Bare>,
    /// It reads untrusted input: the orchestrator never reaches it.
    pub untrusted: bool,
}

/// The sandbox `def` starts with `prompt` (none or blank: its default).
/// Refused while the definition still needs setting up, or is deleted.
pub fn launch(def: &AgentDef, prompt: Option<&str>) -> Result<Launch, String> {
    if def.deleted {
        return Err(format!("the custom agent {} was deleted", def.name));
    }
    if let Some(why) = &def.setup {
        return Err(format!("{} cannot start yet. {why}", def.name));
    }
    def.check()?;
    Ok(Launch {
        projects: def
            .repos
            .iter()
            .map(|url| ProjectSource::Git {
                url: url.clone(),
                branch: None,
            })
            .collect(),
        spec: AgentSpec {
            harness: def.harness.clone(),
            prompt: def.prompt_for(prompt),
        },
        credentials: def.credentials.clone(),
        network: def.network.clone(),
        size: def.size,
        model: def.model.clone(),
        instructions: Some(def.instructions.trim())
            .filter(|i| !i.is_empty())
            .map(str::to_owned),
        no_delegate: !def.delegate,
        bare: def.bare,
        untrusted: def.untrusted_input,
    })
}
