//! Credential plug-ins on this machine (`crate::cred_plugin`): installing
//! and removing them, the owner's at the machine only (`authz`), and the
//! credentials they serve, kept on the control plane like any other.

use super::Daemon;
use crate::authz::Principal;
use crate::cred_plugin::{Install, Store};
use crate::vault::{Credential, PLUGIN_ENV, PluginCred};
use dine_proto::cred_plugin::PluginInfo;
use dine_proto::{Request, Response};
use std::sync::Arc;

impl Daemon {
    /// Where this machine keeps its plug-ins.
    pub(super) fn cred_plugin_store(&self) -> Store {
        Store::new(self.data_dir.join("cred-plugins"))
    }

    pub(super) fn cred_plugin_list(&self) -> Response {
        let plugins = self
            .cred_plugin_store()
            .list()
            .into_iter()
            .map(|r| match r {
                Ok(i) => PluginInfo {
                    name: i.manifest.name.clone(),
                    manifest: Some(i.manifest),
                    digest: i.digest,
                    problem: None,
                },
                Err(e) => PluginInfo {
                    name: e
                        .strip_prefix("plug-in ")
                        .and_then(|r| r.split_whitespace().next())
                        .unwrap_or_default()
                        .trim_end_matches(':')
                        .to_owned(),
                    manifest: None,
                    digest: String::new(),
                    problem: Some(e),
                },
            })
            .collect();
        Response::CredPlugins { plugins }
    }

    /// Installs a plug-in from a folder on this machine, then has every
    /// running sandbox holding one of its credentials serve it as it is now.
    pub(super) async fn cred_plugin_install(
        self: &Arc<Self>,
        dir: &str,
        o: Install,
    ) -> anyhow::Result<Response> {
        let dir = std::path::Path::new(dir);
        if !dir.is_absolute() {
            anyhow::bail!("name the plug-in's folder by its full path");
        }
        let store = self.cred_plugin_store();
        let i = tokio::task::spawn_blocking({
            let dir = dir.to_owned();
            move || store.install(&dir, &o)
        })
        .await?
        .map_err(anyhow::Error::msg)?;
        tracing::info!(
            "credential plug-in {} installed from {}, sha256 {}, port {}, upstreams {}",
            i.manifest.name,
            dir.display(),
            i.digest,
            i.manifest.port,
            i.manifest.upstreams.join(", ")
        );
        self.plugin_changed(&i.manifest.name).await;
        Ok(Response::CredPlugins {
            plugins: vec![PluginInfo {
                name: i.manifest.name.clone(),
                manifest: Some(i.manifest),
                digest: i.digest,
                problem: None,
            }],
        })
    }

    /// Removes a plug-in: every process of it, and their sessions, end now.
    pub(super) async fn cred_plugin_remove(
        self: &Arc<Self>,
        name: &str,
    ) -> anyhow::Result<Response> {
        self.stop_plugin_everywhere(name);
        self.cred_plugin_store()
            .remove(name)
            .map_err(anyhow::Error::msg)?;
        tracing::info!("credential plug-in {name} removed");
        self.plugin_changed(name).await;
        Ok(Response::Ok)
    }

    /// The running sandboxes holding a credential of plug-in `name` serve
    /// it, and name it in their profile, as it is installed now.
    async fn plugin_changed(self: &Arc<Self>, name: &str) {
        let running: Vec<crate::model::Workspace> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .filter(|w| w.state == dine_proto::SandboxState::Running)
            .cloned()
            .collect();
        for w in running {
            let Ok(held) = self.held_credentials(&w) else {
                continue;
            };
            let holds = held.iter().any(|c| {
                w.policy.credentials.contains(&c.name)
                    && c.plugin.as_ref().is_some_and(|p| p.plugin == name)
            });
            if !holds {
                continue;
            }
            self.ensure_services(&w.id);
            if let Ok(msb) = self.msb_for(&w)
                && let Err(e) = self.write_plugin_env(&msb, &w, &held).await
            {
                tracing::warn!("the plug-in variables of {}: {e:#}", w.id);
            }
        }
    }

    /// Checks a plug-in credential against the plug-in as installed here,
    /// before it is stored here or passed to the control plane.
    pub(super) fn cred_plugin_check(&self, req: &Request) -> anyhow::Result<()> {
        let Request::CredPluginAdd {
            plugin,
            fields,
            secrets,
            ..
        } = req
        else {
            return Ok(());
        };
        let i = self
            .cred_plugin_store()
            .get(plugin)
            .map_err(anyhow::Error::msg)?;
        i.manifest
            .check_values(fields, &secrets.0)
            .map_err(anyhow::Error::msg)
    }

    /// Stores a plug-in credential (checked by `cred_plugin_check` on the
    /// machine that was asked). Its secrets are sealed and never sent back.
    pub(super) fn cred_plugin_add(&self, req: Request, p: &Principal) -> anyhow::Result<Response> {
        let Request::CredPluginAdd {
            name,
            plugin,
            fields,
            secrets,
            tags,
        } = req
        else {
            unreachable!("only CredPluginAdd comes here")
        };
        let tags = dine_proto::cred_tags(&tags).map_err(anyhow::Error::msg)?;
        let scope = self.scope_of(p);
        let stored = scope.stored_name(&name).map_err(|e| anyhow::anyhow!(e))?;
        if self.vault.list()?.iter().any(|c| c.name == stored) {
            anyhow::bail!(
                "a credential named {name} exists already; pick another name or remove it first"
            );
        }
        let value = serde_json::to_string(&secrets.0)?;
        let c = Credential {
            name: stored.clone(),
            env: PLUGIN_ENV.into(),
            value,
            grant_by_default: Some(false),
            tags,
            plugin: Some(PluginCred { plugin, fields }),
            ..Default::default()
        };
        self.vault.add(c).map_err(|e| match e {
            crate::vault::VaultError::BadValue => anyhow::anyhow!(
                "dine cannot keep this credential: its fields or secrets are not in the form a plug-in credential takes"
            ),
            e => e.into(),
        })?;
        let c = self
            .vault
            .list()?
            .into_iter()
            .find(|c| c.name == stored)
            .ok_or_else(|| anyhow::anyhow!("the credential was not kept"))?;
        Ok(Response::Credentials {
            credentials: vec![self.cred_info(c, &scope)],
        })
    }
}
