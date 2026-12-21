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

#[derive(clap::Subcommand)]
pub enum ProviderCmd {
    /// Add one of your providers (or change it): an OpenAI-compatible or
    /// Anthropic-compatible server, kept in the fleet's Pi models.json.
    Add {
        /// The first half of its models' names: a-z, 0-9 and -.
        id: String,
        #[arg(long, default_value = "")]
        name: String,
        /// Like https://llm.example.com/v1.
        #[arg(long)]
        base_url: String,
        /// `openai` (the default) or `anthropic`.
        #[arg(long, default_value = "openai")]
        api: String,
        /// The variable of the stored credential its requests carry; its
        /// hosts must include the base URL's. Without it: no key.
        #[arg(long)]
        env: Option<String>,
        /// A model it serves. Repeat for more.
        #[arg(long = "model")]
        models: Vec<String>,
        /// Also take every model its GET /models lists.
        #[arg(long)]
        fetch: bool,
    },
    /// Remove one of your providers.
    Rm { id: String },
}

fn settings_or_fail(r: Response) -> anyhow::Result<()> {
    match r {
        Response::MachineSettings { .. } => Ok(()),
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected answer: {other:?}"),
    }
}

pub async fn provider(
    connect: impl AsyncFn() -> anyhow::Result<Client>,
    cmd: ProviderCmd,
) -> anyhow::Result<()> {
    match cmd {
        ProviderCmd::Rm { id } => {
            settings_or_fail(
                connect()
                    .await?
                    .request(&Request::ProviderDelete { id: id.clone() })
                    .await?,
            )?;
            println!("{id} is no longer one of your providers");
        }
        ProviderCmd::Add {
            id,
            name,
            base_url,
            api,
            env,
            models,
            fetch,
        } => {
            let api = match api.as_str() {
                "openai" => dine_proto::models::ProviderApi::OpenAi,
                "anthropic" => dine_proto::models::ProviderApi::Anthropic,
                other => anyhow::bail!("--api takes openai or anthropic, not {other}"),
            };
            let mut list: Vec<dine_proto::models::ModelEntry> = models
                .iter()
                .map(|m| dine_proto::models::ModelEntry {
                    id: m.clone(),
                    name: m.clone(),
                    context: None,
                    reasoning: false,
                    images: false,
                })
                .collect();
            if fetch {
                let req = Request::ProviderModels {
                    base_url: base_url.clone(),
                    env: env.clone(),
                };
                match connect().await?.request(&req).await? {
                    Response::ProviderModels { models } => {
                        for m in models {
                            if !list.iter().any(|x| x.id == m.id) {
                                list.push(m);
                            }
                        }
                    }
                    Response::Error { message } => anyhow::bail!(message),
                    other => anyhow::bail!("unexpected answer: {other:?}"),
                }
            }
            let req = Request::ProviderSave {
                provider: dine_proto::models::ProviderDraft {
                    id: id.clone(),
                    name,
                    api,
                    base_url,
                    env,
                    models: list.clone(),
                },
            };
            settings_or_fail(connect().await?.request(&req).await?)?;
            println!("{id}: {} models", list.len());
            for m in &list {
                println!("  {id}/{}", m.id);
            }
        }
    }
    Ok(())
}
