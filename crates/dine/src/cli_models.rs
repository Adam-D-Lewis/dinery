//! `dine models`, and the harness `dine new --model` picks when no agent is
//! named (docs/design/models.md).

use dine::client::Client;
use dine_proto::models::{ProviderInfo, ProviderSource};
use dine_proto::{Request, Response};

async fn catalogue(c: Client) -> anyhow::Result<(Vec<ProviderInfo>, Option<String>)> {
    match c.request(&Request::Models).await? {
        Response::Models {
            providers,
            default_model,
        } => Ok((providers, default_model)),
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected answer: {other:?}"),
    }
}

/// What a provider's models need, in a line.
fn needs(p: &ProviderInfo) -> String {
    match (&p.env, p.credentials.as_slice(), &p.preset) {
        (None, _, _) => "no key needed".into(),
        (Some(_), [one], _) => format!("credential {one}"),
        (Some(_), [], Some(preset)) => {
            format!("no credential (add one: dine cred add {preset} --preset {preset})")
        }
        (Some(env), [], None) => format!("no credential holding {env}"),
        (Some(_), many, _) => format!("credentials {} (choose with --cred)", many.join(", ")),
    }
}

/// Every provider, or those whose id or a model of which matches `filter`,
/// with their models as `dine new --model` takes them.
pub async fn list(c: Client, filter: Option<String>) -> anyhow::Result<()> {
    let (providers, default_model) = catalogue(c).await?;
    let f = filter.as_deref().map(str::to_lowercase);
    for p in &providers {
        let whole = f.as_deref().is_none_or(|f| p.id == f);
        let models: Vec<_> = p
            .models
            .iter()
            .filter(|m| {
                whole
                    || f.as_deref()
                        .is_some_and(|f| m.id.to_lowercase().contains(f))
            })
            .collect();
        if models.is_empty() && !whole {
            continue;
        }
        let from = match p.source {
            ProviderSource::Builtin => "",
            ProviderSource::Added => ", added",
            ProviderSource::PiModels => ", from Pi models.json",
        };
        let runs: Vec<&str> = p
            .harnesses
            .iter()
            .map(|h| dine::presets::find(h).map_or(h.as_str(), |x| x.name))
            .collect();
        println!(
            "{} ({}{from}): {}; runs in {}",
            p.name,
            p.id,
            needs(p),
            runs.join(", ")
        );
        if let Some(why) = &p.unavailable {
            println!("  unavailable here: {why}");
        }
        if f.is_none() {
            println!(
                "  {} models; `dine models {}` lists them",
                models.len(),
                p.id
            );
            continue;
        }
        for m in models {
            println!("  {}/{}  {}", p.id, m.id, m.name);
        }
    }
    if let Some(d) = default_model {
        println!("Default for Pi: {d}");
    }
    Ok(())
}

/// The harness that runs `model` first, for `dine new --model` without
/// `--agent`.
pub async fn harness_for(c: Client, model: &str) -> anyhow::Result<String> {
    let (providers, _) = catalogue(c).await?;
    let Some((provider, _)) = dine_proto::models::split(model) else {
        anyhow::bail!(
            "{model} names no provider: give provider/model (see `dine models`), or choose the agent with --agent"
        );
    };
    match providers.iter().find(|p| p.id == provider) {
        Some(p) => Ok(p.harnesses[0].clone()),
        None => {
            let ids: Vec<&str> = providers.iter().map(|p| p.id.as_str()).collect();
            anyhow::bail!(
                "no provider {provider}; the catalogue has {} (or choose the agent with --agent)",
                ids.join(", ")
            )
        }
    }
}

#[derive(clap::Subcommand)]
pub enum ModelCmd {
    /// Move AGENT to MODEL (provider/model, see `dine models`), keeping its
    /// conversation.
    Set {
        agent: dine_proto::AgentId,
        model: String,
        /// Also grant this credential, which the model's provider needs and
        /// the sandbox does not hold yet; the sandbox restarts to take it.
        #[arg(long)]
        grant: Option<String>,
    },
}

pub async fn model(c: Client, cmd: ModelCmd) -> anyhow::Result<()> {
    let ModelCmd::Set {
        agent,
        model,
        grant,
    } = cmd;
    if let Some(g) = &grant {
        eprintln!("{model} grants credential {g} to {}", agent.workspace);
    }
    let req = Request::SetModel {
        agent: agent.clone(),
        model: model.clone(),
        grant,
    };
    match c.request(&req).await? {
        Response::Ok => {
            println!("{agent} restarts on {model}, in the same conversation");
            Ok(())
        }
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected answer: {other:?}"),
    }
}
