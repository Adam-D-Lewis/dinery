//! The fleet's model catalogue (docs/design/models.md): built-in providers
//! with their models from Pi's own catalogue, plus the providers in the Pi
//! models.json the owner set by hand. Which harness runs which model, which
//! stored credential a model needs, and the Pi config that reaches it.

use crate::vault::Credential;
use dine_proto::models::{ModelEntry, ProviderApi, ProviderInfo, ProviderSource, split};
use serde_json::{Map, Value, json};

/// A provider dine knows, with a credential preset for its key.
struct Builtin {
    id: &'static str,
    name: &'static str,
    api: ProviderApi,
    base_url: &'static str,
    /// Its key's variable, then any other variable that also signs in to
    /// it (the `claude` subscription token for Anthropic).
    envs: &'static [&'static str],
    preset: &'static str,
    harnesses: &'static [&'static str],
    /// Pi's own provider sends the key in a header dine's credential does
    /// not swap, so dine writes its models into Pi's models.json as
    /// OpenAI-compatible ones at `base_url` (docs/design/models.md,
    /// Fireworks).
    pi_entry: bool,
}

const BUILTIN: &[Builtin] = &[
    Builtin {
        id: "anthropic",
        name: "Anthropic",
        api: ProviderApi::Anthropic,
        base_url: "https://api.anthropic.com",
        envs: &["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN"],
        preset: "anthropic",
        harnesses: &["claude", "pi"],
        pi_entry: false,
    },
    Builtin {
        id: "openai",
        name: "OpenAI",
        api: ProviderApi::OpenAi,
        base_url: "https://api.openai.com/v1",
        envs: &["OPENAI_API_KEY"],
        preset: "openai",
        harnesses: &["codex", "pi"],
        pi_entry: false,
    },
    Builtin {
        id: "fireworks",
        name: "Fireworks",
        api: ProviderApi::OpenAi,
        base_url: "https://api.fireworks.ai/inference/v1",
        envs: &["FIREWORKS_API_KEY"],
        preset: "fireworks",
        harnesses: &["pi"],
        pi_entry: true,
    },
    Builtin {
        id: "openrouter",
        name: "OpenRouter",
        api: ProviderApi::OpenAi,
        base_url: "https://openrouter.ai/api/v1",
        envs: &["OPENROUTER_API_KEY"],
        preset: "openrouter",
        harnesses: &["pi"],
        pi_entry: true,
    },
    Builtin {
        id: "google",
        name: "Gemini",
        api: ProviderApi::Google,
        base_url: "https://generativelanguage.googleapis.com/v1beta",
        envs: &["GEMINI_API_KEY"],
        preset: "gemini",
        harnesses: &["pi"],
        pi_entry: false,
    },
    Builtin {
        id: "huggingface",
        name: "Hugging Face",
        api: ProviderApi::OpenAi,
        base_url: "https://router.huggingface.co/v1",
        envs: &["HF_TOKEN"],
        preset: "huggingface",
        harnesses: &["pi"],
        pi_entry: false,
    },
];

/// The model lists, from Pi's catalogue (`scripts/models-catalogue.mjs`).
const BUILTIN_MODELS: &str = include_str!("models/builtin.json");

fn builtin_models(provider: &str) -> Vec<ModelEntry> {
    let v: Value = serde_json::from_str(BUILTIN_MODELS).expect("builtin.json is valid");
    serde_json::from_value(v["providers"][provider].clone()).unwrap_or_default()
}

fn builtin(id: &str) -> Option<&'static Builtin> {
    BUILTIN.iter().find(|b| b.id == id)
}

/// The host of a base URL, lower-cased, without port or brackets.
pub fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next()?,
        None => authority.rsplit_once(':').map_or(authority, |(h, _)| h),
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// The port of a base URL: its own, else the scheme's.
pub fn url_port(url: &str) -> Option<u16> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let after = match authority.strip_prefix('[') {
        Some(v6) => v6.split_once(']')?.1,
        None => authority.rsplit_once(':').map_or("", |(_, p)| p),
    };
    match after.trim_start_matches(':') {
        "" => match scheme.to_ascii_lowercase().as_str() {
            "https" => Some(443),
            "http" => Some(80),
            _ => None,
        },
        p => p.parse().ok(),
    }
}

/// Whether credential host pattern `pattern` (`api.x.com`, `*.x.com`)
/// covers `host`.
fn covers(pattern: &str, host: &str) -> bool {
    match pattern.strip_prefix("*.") {
        Some(base) => host.ends_with(&format!(".{base}")),
        None => pattern.eq_ignore_ascii_case(host),
    }
}

/// The stored credentials that may carry `p`'s key: its variable, with
/// its host among theirs. A provider that needs no key has none.
pub fn fitting<'a>(p: &ProviderInfo, creds: &'a [Credential]) -> Vec<&'a Credential> {
    let Some(host) = url_host(&p.base_url) else {
        return vec![];
    };
    let envs: Vec<&str> = match builtin(&p.id) {
        Some(b) if p.env.as_deref() == Some(b.envs[0]) => b.envs.to_vec(),
        _ => p.env.iter().map(String::as_str).collect(),
    };
    creds
        .iter()
        .filter(|c| envs.contains(&c.env.as_str()) && c.hosts.iter().any(|h| covers(h, &host)))
        .collect()
}

/// Pi's `api` value for a provider kind.
fn api_of(pi_api: Option<&str>) -> ProviderApi {
    match pi_api.unwrap_or("openai-completions") {
        a if a.starts_with("anthropic") => ProviderApi::Anthropic,
        a if a.starts_with("google") => ProviderApi::Google,
        _ => ProviderApi::OpenAi,
    }
}

/// A Pi `apiKey` that names a variable (`$NAME`), as the variable.
fn key_env(api_key: Option<&str>) -> Option<String> {
    let name = api_key?.strip_prefix('$')?;
    let ok = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    ok.then(|| name.to_owned())
}

fn pi_model(m: &Value) -> Option<ModelEntry> {
    let id = m.get("id")?.as_str()?.to_owned();
    Some(ModelEntry {
        name: m
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(&id)
            .to_owned(),
        context: m.get("contextWindow").and_then(Value::as_u64),
        reasoning: m.get("reasoning").and_then(Value::as_bool).unwrap_or(false),
        images: m
            .get("input")
            .and_then(Value::as_array)
            .is_some_and(|i| i.iter().any(|x| x == "image")),
        id,
    })
}

/// The providers of a Pi models.json, as the catalogue lists them.
fn pi_providers(pi_models: Option<&str>) -> Vec<(String, Value)> {
    let Some(v) = pi_models.and_then(|t| serde_json::from_str::<Value>(t).ok()) else {
        return vec![];
    };
    match v.get("providers") {
        Some(Value::Object(m)) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        _ => vec![],
    }
}

/// The catalogue for a person holding `creds`, with the fleet's Pi
/// models.json: built-in providers first, then the hand-made ones. A
/// hand-made entry for a built-in provider keeps the built-in models and
/// adds its own.
pub fn catalogue(pi_models: Option<&str>, creds: &[Credential]) -> Vec<ProviderInfo> {
    let mut out: Vec<ProviderInfo> = BUILTIN
        .iter()
        .map(|b| ProviderInfo {
            id: b.id.into(),
            name: b.name.into(),
            api: b.api,
            base_url: b.base_url.into(),
            env: Some(b.envs[0].into()),
            preset: Some(b.preset.into()),
            credentials: vec![],
            source: ProviderSource::Builtin,
            harnesses: b.harnesses.iter().map(|h| h.to_string()).collect(),
            unavailable: None,
            models: builtin_models(b.id),
        })
        .collect();
    for (id, e) in pi_providers(pi_models) {
        let models: Vec<ModelEntry> = e
            .get("models")
            .and_then(Value::as_array)
            .map(|ms| ms.iter().filter_map(pi_model).collect())
            .unwrap_or_default();
        let base = e.get("baseUrl").and_then(Value::as_str).map(str::to_owned);
        let env = key_env(e.get("apiKey").and_then(Value::as_str));
        if let Some(p) = out.iter_mut().find(|p| p.id == id) {
            p.source = ProviderSource::PiModels;
            // The key stays the provider's own: a hand-made entry cannot
            // make a built-in provider take another credential.
            if let Some(b) = base {
                p.base_url = b;
            }
            for m in models.into_iter().rev() {
                p.models.retain(|x| x.id != m.id);
                p.models.insert(0, m);
            }
            continue;
        }
        let Some(base) = base else { continue };
        out.push(ProviderInfo {
            name: e
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_owned(),
            id,
            api: api_of(e.get("api").and_then(Value::as_str)),
            base_url: base,
            env,
            preset: None,
            credentials: vec![],
            source: ProviderSource::PiModels,
            harnesses: vec!["pi".into()],
            unavailable: None,
            models,
        });
    }
    for p in &mut out {
        p.credentials = fitting(p, creds).iter().map(|c| c.name.clone()).collect();
    }
    out
}

/// The provider of model `model` (`provider/model`). None for a bare model
/// name or a provider the catalogue does not list (one of Pi's own).
pub fn find<'a>(cat: &'a [ProviderInfo], model: &str) -> Option<&'a ProviderInfo> {
    let (provider, _) = split(model)?;
    cat.iter().find(|p| p.id == provider)
}

/// Refuses model `model` of `p` for harness `harness`, naming those that
/// run it.
pub fn check_harness(p: &ProviderInfo, harness: &str, model: &str) -> anyhow::Result<()> {
    if p.harnesses.iter().any(|h| h == harness) {
        return Ok(());
    }
    let names: Vec<&str> = p
        .harnesses
        .iter()
        .filter_map(|h| crate::presets::find(h).map(|p| p.name))
        .collect();
    let this = crate::presets::find(harness).map_or(harness, |p| p.name);
    anyhow::bail!(
        "{this} cannot run {} models such as {model}; {} can",
        p.name,
        names.join(" or ")
    )
}

/// The model as harness `harness` takes it on its command line: Claude
/// Code and Codex take the bare name of their own provider's model.
pub fn launch_model<'a>(harness: Option<&str>, model: &'a str) -> &'a str {
    match (harness, split(model)) {
        (Some("claude"), Some(("anthropic", m))) | (Some("codex"), Some(("openai", m))) => m,
        _ => model,
    }
}

/// The credential to grant for `p`: one of `chosen` that fits, else the
/// only fitting one the person holds. Refused, saying what to do, when
/// none fits or several do. None when the provider needs no key or a
/// chosen one fits already.
pub fn credential_for(
    p: &ProviderInfo,
    model: &str,
    chosen: &[String],
    mine: &[Credential],
) -> anyhow::Result<Option<String>> {
    let Some(env) = &p.env else {
        return Ok(None);
    };
    let fit = fitting(p, mine);
    if fit.iter().any(|c| chosen.contains(&c.name)) {
        return Ok(None);
    }
    match fit.as_slice() {
        [one] => Ok(Some(one.name.clone())),
        [] => {
            let add = match &p.preset {
                Some(preset) => format!("dine cred add {preset} --preset {preset}"),
                None => format!(
                    "dine cred add NAME --env {env} --host {}",
                    url_host(&p.base_url).unwrap_or_default()
                ),
            };
            anyhow::bail!(
                "{model} needs a stored credential for {} ({env}), and you have none: add one with `{add}`",
                p.name
            )
        }
        many => {
            let names: Vec<&str> = many.iter().map(|c| c.name.as_str()).collect();
            anyhow::bail!(
                "{model} can use any of your credentials {}; name the one to use",
                names.join(", ")
            )
        }
    }
}

/// The sandbox's Pi models.json `now` with what `models` need added, when
/// that changes it. A file that is not JSON is left as it is: Pi says what
/// is wrong with it.
pub fn pi_models_merge(now: Option<&str>, models: &[&str]) -> Option<String> {
    let before: Option<Value> = match now {
        Some(t) => Some(serde_json::from_str(t).ok()?),
        None => None,
    };
    let after = pi_models_for(now, models)?;
    let parsed: Value = serde_json::from_str(&after).ok()?;
    (before.as_ref() != Some(&parsed)).then_some(after)
}

/// Pi's models.json for a sandbox whose agents use `models`: the fleet's
/// own file, plus an OpenAI-compatible entry for every model of each
/// built-in provider Pi cannot reach with dine's credential as it is. The
/// fleet's own entries win, field by field and model by model.
pub fn pi_models_for(fleet: Option<&str>, models: &[&str]) -> Option<String> {
    let mut written: Vec<&Builtin> = Vec::new();
    for m in models {
        if let Some(b) = split(m).and_then(|(p, _)| builtin(p))
            && b.pi_entry
            && !written.iter().any(|w| w.id == b.id)
        {
            written.push(b);
        }
    }
    if written.is_empty() {
        return fleet.map(str::to_owned);
    }
    let mut root: Value = fleet
        .and_then(|t| serde_json::from_str(t).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    if !root.get("providers").is_some_and(Value::is_object) {
        root["providers"] = json!({});
    }
    let providers = root["providers"].as_object_mut().expect("an object");
    for b in written {
        let mut entry = providers
            .remove(b.id)
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        let theirs: Vec<Value> = entry
            .get("models")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut list: Vec<Value> = builtin_models(b.id)
            .into_iter()
            .filter(|m| !theirs.iter().any(|t| t["id"] == m.id.as_str()))
            .map(|m| {
                let mut v = Map::new();
                v.insert("id".into(), m.id.into());
                v.insert("name".into(), m.name.into());
                v.insert("api".into(), "openai-completions".into());
                v.insert("baseUrl".into(), b.base_url.into());
                v.insert("reasoning".into(), m.reasoning.into());
                v.insert(
                    "input".into(),
                    match m.images {
                        true => json!(["text", "image"]),
                        false => json!(["text"]),
                    },
                );
                if let Some(c) = m.context {
                    v.insert("contextWindow".into(), c.into());
                }
                Value::Object(v)
            })
            .collect();
        list.extend(theirs);
        entry["models"] = Value::Array(list);
        providers.insert(b.id.into(), entry);
    }
    Some(format!("{root:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cred(name: &str, env: &str, host: &str) -> Credential {
        serde_json::from_value(json!({"name": name, "env": env, "hosts": [host], "value": "v"}))
            .unwrap()
    }

    #[test]
    fn a_credential_fits_only_a_provider_on_one_of_its_hosts() {
        let fw = cred("fireworks", "FIREWORKS_API_KEY", "api.fireworks.ai");
        let elsewhere = cred("other", "FIREWORKS_API_KEY", "evil.example.com");
        let creds = [fw, elsewhere];
        let cat = catalogue(None, &creds);
        let p = find(&cat, "fireworks/accounts/fireworks/models/x").unwrap();
        assert_eq!(p.credentials, ["fireworks"]);
        // A hand-made provider pointing elsewhere gets no key that is not
        // for its host, whatever variable it names.
        let pi = r#"{"providers":{"lab":{"baseUrl":"https://llm.example.org/v1","apiKey":"$FIREWORKS_API_KEY","models":[{"id":"m"}]}}}"#;
        let cat = catalogue(Some(pi), &creds);
        let lab = find(&cat, "lab/m").unwrap();
        assert_eq!(lab.source, ProviderSource::PiModels);
        assert!(lab.credentials.is_empty());
        assert!(credential_for(lab, "lab/m", &[], &creds).is_err());
    }

    #[test]
    fn the_owners_own_pi_entry_for_a_provider_wins_and_its_other_models_still_work() {
        let fleet = r#"{"providers":{"fireworks":{"name":"Mine","models":[{"id":"accounts/fireworks/routers/deepseek-v4p1-flash-1017-ultrafast","name":"Ultra","contextWindow":5}]},"homelab":{"baseUrl":"https://llm.example.org/v1"}}}"#;
        let out = pi_models_for(Some(fleet), &["fireworks/x"]).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            v["providers"]["homelab"]["baseUrl"],
            "https://llm.example.org/v1"
        );
        let fw = &v["providers"]["fireworks"];
        assert_eq!(fw["name"], "Mine");
        let models = fw["models"].as_array().unwrap();
        let ultra: Vec<_> = models
            .iter()
            .filter(|m| m["id"] == "accounts/fireworks/routers/deepseek-v4p1-flash-1017-ultrafast")
            .collect();
        assert_eq!(ultra.len(), 1);
        assert_eq!(ultra[0]["contextWindow"], 5);
        assert!(
            models
                .iter()
                .any(|m| m["id"] == "accounts/fireworks/models/glm-5p3"
                    && m["api"] == "openai-completions")
        );
        // A sandbox on no such provider gets the fleet's file as it is.
        assert_eq!(
            pi_models_for(Some(fleet), &["anthropic/claude-opus-5-5"]).as_deref(),
            Some(fleet)
        );
    }

    #[test]
    fn a_hand_made_entry_cannot_point_a_built_in_provider_at_another_credential() {
        let gh = cred("github", "GH_TOKEN", "api.fireworks.ai");
        let pi = r#"{"providers":{"fireworks":{"apiKey":"$GH_TOKEN","models":[{"id":"m"}]}}}"#;
        let cat = catalogue(Some(pi), std::slice::from_ref(&gh));
        let fw = find(&cat, "fireworks/m").unwrap();
        assert_eq!(fw.env.as_deref(), Some("FIREWORKS_API_KEY"));
        assert!(fw.credentials.is_empty());
    }

    #[test]
    fn a_base_urls_port_is_its_own_or_its_schemes() {
        assert_eq!(url_port("https://llm.example.org/v1"), Some(443));
        assert_eq!(url_port("http://10.0.0.5:8080/v1"), Some(8080));
        assert_eq!(url_port("http://[fd00::1]:9000/v1"), Some(9000));
        assert_eq!(url_port("http://[fd00::1]/v1"), Some(80));
        assert_eq!(url_port("ftp://x/"), None);
    }

    #[test]
    fn claude_code_and_codex_take_their_own_providers_models_by_bare_name() {
        assert_eq!(
            launch_model(Some("claude"), "anthropic/claude-opus-5-5"),
            "claude-opus-5-5"
        );
        assert_eq!(launch_model(Some("codex"), "openai/gpt-5"), "gpt-5");
        assert_eq!(
            launch_model(Some("pi"), "anthropic/claude-opus-5-5"),
            "anthropic/claude-opus-5-5"
        );
        assert_eq!(
            launch_model(Some("claude"), "claude-opus-5-5"),
            "claude-opus-5-5"
        );
    }
}
