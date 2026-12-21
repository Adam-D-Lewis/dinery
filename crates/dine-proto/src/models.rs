//! The fleet's model catalogue as the CLI, the app and the orchestrator
//! see it (`Request::Models`, docs/design/models.md).

use serde::{Deserialize, Serialize};

/// The API a provider speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderApi {
    /// OpenAI's chat completions, as most servers offer it.
    OpenAi,
    Anthropic,
    Google,
}

/// Where a provider in the catalogue comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderSource {
    /// Known to dine, with a credential preset.
    Builtin,
    /// Added by the owner (Settings > Providers).
    Added,
    /// From the Pi models.json set by hand (`dine machine set --pi-models`).
    PiModels,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelEntry {
    pub id: String,
    pub name: String,
    /// The context window in tokens, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub images: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInfo {
    /// The first half of a model's name: `fireworks` in
    /// `fireworks/accounts/fireworks/models/...`.
    pub id: String,
    pub name: String,
    pub api: ProviderApi,
    pub base_url: String,
    /// The variable its key is read from (`FIREWORKS_API_KEY`). None: it
    /// needs no key, like a server on the owner's own network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    /// The credential preset that makes such a key (`dine cred add NAME
    /// --preset PRESET`), when dine has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// The asker's stored credentials that fit it: its variable, with the
    /// provider's host among their hosts.
    #[serde(default)]
    pub credentials: Vec<String>,
    pub source: ProviderSource,
    /// The harnesses that run its models, the one a start picks first.
    pub harnesses: Vec<String>,
    /// Why its models cannot be used from this machine. None: they can.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
    pub models: Vec<ModelEntry>,
}

/// A provider the owner adds or changes (Settings > Providers, `dine
/// provider add`): kept in the fleet's Pi models.json with the others.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderDraft {
    /// The first half of its models' names: a-z, 0-9 and -.
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub api: ProviderApi,
    pub base_url: String,
    /// The variable of the stored credential its requests carry; none for
    /// a server that needs no key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    pub models: Vec<ModelEntry>,
}

/// `provider/model`, split at the first `/`. None for a bare model name
/// (`claude-sonnet-5-5`), which the agent's own flag takes as it is.
pub fn split(model: &str) -> Option<(&str, &str)> {
    model
        .split_once('/')
        .filter(|(p, m)| !p.is_empty() && !m.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_name_splits_at_its_first_slash_only() {
        assert_eq!(
            split("fireworks/accounts/fireworks/routers/x"),
            Some(("fireworks", "accounts/fireworks/routers/x"))
        );
        assert_eq!(split("claude-sonnet-5-5"), None);
        assert_eq!(split("/x"), None);
    }
}
