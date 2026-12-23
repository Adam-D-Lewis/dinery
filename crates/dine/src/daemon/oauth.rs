//! OAuth refresh credentials on the host. dined holds the refresh token
//! and client secret, refreshes the access token before it expires, and
//! hands running sandboxes each new access token live (`msb modify
//! --secret`), so a sandbox only ever sees a placeholder for it.

use super::{Daemon, now};
use crate::authz::Principal;
use crate::oauth::{Refresh, RefreshError, refresh};
use crate::vault::Credential;
use dine_proto::{Response, SandboxState, WorkspaceId};
use std::sync::Arc;

/// How long after its access token expired an unused connection is
/// refreshed anyway, to find out whether it still works.
const IDLE_CHECK_SECS: u64 = 23 * 3600;

/// How often dined looks for tokens to refresh and sandboxes to update.
const EVERY: std::time::Duration = std::time::Duration::from_secs(60);

pub struct OauthAdd {
    pub name: String,
    pub env: String,
    pub hosts: Vec<String>,
    pub client_id: String,
    pub client_secret: String,
    pub refresh_token: String,
    pub token_url: String,
}

impl Daemon {
    /// Stores an OAuth refresh credential after one refresh proves it
    /// works. The access token goes only in the Authorization header.
    pub(super) async fn cred_add_oauth(
        self: &Arc<Self>,
        a: OauthAdd,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let scope = self.scope_of(p);
        let name = scope.stored_name(&a.name).map_err(|e| anyhow::anyhow!(e))?;
        let mut r = Refresh {
            token_url: a.token_url,
            client_id: a.client_id,
            client_secret: a.client_secret,
            refresh_token: a.refresh_token,
            ..Default::default()
        };
        // Checked before anything is sent anywhere.
        let mut c = Credential {
            name,
            env: a.env,
            hosts: a.hosts,
            value: "unset".into(),
            headers: vec!["Authorization".into()],
            oauth: Some(r.clone()),
            ..Default::default()
        };
        crate::vault::check(&c)?;
        let fresh = refresh(&self.oauth_http, &r, now())
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        r.expires = fresh.expires;
        r.scopes = fresh.scopes;
        if let Some(rotated) = fresh.refresh_token {
            r.refresh_token = rotated;
        }
        c.value = fresh.access_token;
        c.oauth = Some(r);
        self.vault.add(c)?;
        self.oauth_wake.notify_one();
        Ok(Response::Ok)
    }

    /// Refreshes every OAuth credential among `names` (all, for `None`)
    /// whose access token expires soon. Returns those refreshed.
    pub(super) async fn refresh_oauth(&self, names: Option<&[String]>) -> Vec<String> {
        // A part of a GitHub connection that reaches more than the
        // connection does now is due at once, however long its token lasts.
        let due = |vault: &[Credential]| -> Vec<Credential> {
            vault
                .iter()
                .filter(|c| names.is_none_or(|n| n.contains(&c.name)))
                .filter(|c| {
                    c.oauth.as_ref().is_some_and(|o| o.due(now()))
                        || (c.value != crate::github_app::NO_TOKEN
                            && crate::github_limit::outgrown(vault, c).is_some())
                })
                .cloned()
                .collect()
        };
        // Nothing to do waits for no other's refresh.
        if due(&self.vault.list().unwrap_or_default()).is_empty() {
            return Vec::new();
        }
        // One refresh at a time, reading the vault after the last one: two at
        // once would send the same refresh token twice, and a provider that
        // rotates them may take reuse as theft and revoke the whole grant.
        let _one = self.oauth_refreshing.lock().await;
        let vault = self.vault.list().unwrap_or_default();
        let mut done = Vec::new();
        for c in due(&vault) {
            let Some(o) = &c.oauth else { continue };
            // Whoever asks, and whatever was meant when they did: a part of
            // a GitHub connection is minted only within its limits now, and
            // the token it holds, which may reach more, is given up.
            if let Some(why) = crate::github_limit::outgrown(&vault, &c) {
                if let Err(e) = self.github_part_outgrown(&c, &why).await {
                    tracing::error!("giving up {}'s token: {e:#}", c.name);
                }
                continue;
            }
            match refresh(&self.oauth_http, o, now()).await {
                Ok(fresh) => {
                    let lasts = fresh.expires.saturating_sub(now());
                    match self.vault.set_fresh(&c.name, &o.refresh_token, fresh) {
                        Ok(true) => {
                            tracing::info!("renewed {}'s access token; it lasts {lasts} s", c.name);
                            done.push(c.name.clone())
                        }
                        Ok(false) => {}
                        Err(e) => tracing::error!("storing {}'s new access token: {e}", c.name),
                    }
                }
                Err(e) => {
                    let refused = matches!(e, RefreshError::Refused(_));
                    let github_app = o.github_installation.is_some();
                    let why = match (&e, &c.connection) {
                        // The app's key mints its tokens: the reason says
                        // what to do (install again, or change the limits).
                        (RefreshError::Refused(why), Some(_)) if github_app => {
                            format!("GitHub refused a new token: {why}")
                        }
                        (RefreshError::Refused(why), Some(conn)) => format!(
                            "{} refused the refresh token ({why}); reconnect it in Settings > Connectors",
                            provider_name(&conn.provider)
                        ),
                        (RefreshError::Refused(why), None) => format!(
                            "Google refused the refresh token ({why}); import it again with `dine cred import-gws`"
                        ),
                        (RefreshError::Failed(why), _) => format!("{why}; trying again shortly"),
                    };
                    tracing::warn!("refreshing {}: {why}", c.name);
                    match self
                        .vault
                        .set_refresh_error(&c.name, &o.refresh_token, &why, refused)
                    {
                        Ok(true) if c.connection.is_some() => self.connection_expired(&c),
                        Ok(_) => {}
                        Err(e) => tracing::error!("recording why {} did not refresh: {e}", c.name),
                    }
                }
            }
        }
        done
    }

    /// Refreshes the OAuth tokens a sandbox about to boot holds, so it
    /// boots with one that lasts.
    pub(super) async fn fresh_tokens(&self, w: &crate::model::Workspace) {
        self.mint_clouds(Some(&w.policy.credentials)).await;
        // Only the control plane holds refresh tokens; it keeps them fresh.
        if self.is_control_plane()
            && self
                .vault
                .list()
                .unwrap_or_default()
                .iter()
                .any(|c| c.oauth.is_some() && w.policy.credentials.contains(&c.name))
        {
            self.refresh_oauth(Some(&w.policy.credentials)).await;
        }
    }

    /// Keeps OAuth tokens that live sandboxes hold fresh, and gives each
    /// live sandbox the current one: once after it boots, and after every
    /// refresh. A sandbox that cannot take it now is tried again next time.
    pub(super) async fn oauth_loop(self: Arc<Self>) {
        // What each sandbox was last given, as a fingerprint of the value:
        // a token minted again within the same second (new limits) is
        // another token, though it expires when the last one did.
        let mut delivered: std::collections::HashMap<(WorkspaceId, String), u64> =
            Default::default();
        let mut changes = self.subscribe();
        loop {
            let live: Vec<crate::model::Workspace> = self
                .workspaces
                .lock()
                .unwrap()
                .values()
                .filter(|w| matches!(w.state, SandboxState::Running))
                .cloned()
                .collect();
            // The control plane refreshes every OAuth credential near its
            // expiry: it cannot see which ones workers' sandboxes hold. But
            // the part of a GitHub connection an agent had goes with it.
            let idle = self.github_idle_parts();
            let mut held: Vec<String> = self
                .vault
                .list()
                .unwrap_or_default()
                .into_iter()
                .filter(|c| c.oauth.as_ref().is_some_and(|o| !o.refused))
                .filter(|c| !idle.contains(&c.name))
                .map(|c| c.name)
                .collect();
            // A connection no sandbox holds is still refreshed daily, so a
            // revoked or expired one asks to be reconnected before an
            // agent needs it.
            held.extend(
                self.vault
                    .list()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|c| c.connection.is_some() && !idle.contains(&c.name))
                    .filter(|c| {
                        c.oauth
                            .as_ref()
                            .is_some_and(|o| !o.refused && o.expires + IDLE_CHECK_SECS <= now())
                    })
                    .map(|c| c.name),
            );
            if !held.is_empty() {
                self.refresh_oauth(Some(&held)).await;
            }
            delivered.retain(|(ws, _), _| live.iter().any(|w| &w.id == ws));
            for w in &live {
                // As the control plane last gave them (a worker's memory).
                let Ok(mut granted) = self.held_credentials(w) else {
                    continue;
                };
                // A worker whose copy is due asks the control plane for the
                // current one itself: news of a refresh can be missed (this
                // dined was restarting, or the message was lost), and the
                // sandbox would keep an expired token for good.
                if !self.is_control_plane()
                    && granted
                        .iter()
                        .any(|c| c.oauth.as_ref().is_some_and(|o| o.due(now())))
                {
                    match self.hold_credentials(w).await {
                        Ok(fresh) => granted = fresh,
                        Err(e) => tracing::debug!(
                            "asking the control plane for {}'s current tokens: {e:#}",
                            w.id
                        ),
                    }
                }
                for c in &granted {
                    let Some(o) = &c.oauth else { continue };
                    let key = (w.id.clone(), c.name.clone());
                    let given = fingerprint(&c.value, o.expires);
                    if delivered.get(&key) == Some(&given) {
                        continue;
                    }
                    match self.rotate(w, c).await {
                        Ok(how) => {
                            tracing::info!("{} has {}'s new access token, {how}", w.id, c.name);
                            delivered.insert(key, given);
                        }
                        Err(e) => tracing::warn!(
                            "giving {} the new access token of {}: {e:#}",
                            w.id,
                            c.name
                        ),
                    }
                }
            }
            // A sandbox that just came up gets its token at once.
            let every = std::env::var("DINE_OAUTH_EVERY_MS")
                .ok()
                .and_then(|v| v.parse().ok())
                .map_or(EVERY, std::time::Duration::from_millis);
            tokio::select! {
                _ = tokio::time::sleep(every) => {}
                _ = self.oauth_wake.notified() => {}
                _ = changes.changed() => {}
            }
        }
    }

    /// Hands one running sandbox `c`'s current value (an access token, or
    /// a token its owner replaced), live. Says which way it went.
    pub(super) async fn rotate(
        &self,
        w: &crate::model::Workspace,
        c: &Credential,
    ) -> anyhow::Result<&'static str> {
        let msb = self.msb_for(w)?;
        let secrets = crate::policy::rotate_args(c);
        if secrets.is_empty() {
            self.refresh_guard(&w.id)?;
            return Ok("through dine's API guard");
        }
        // msb's hosts, and the guard's for the rest of its hosts, if any.
        if let Err(e) = self.refresh_guard(&w.id) {
            tracing::warn!(
                "giving {}'s API guard the new access token of {}: {e:#}",
                w.id,
                c.name
            );
        }
        msb.modify(
            &w.id.sandbox_name(),
            &crate::sandbox::Modify {
                secrets: &secrets,
                ..Default::default()
            },
        )
        .await?;
        Ok("through msb, for connections opened from now on")
    }
}

/// Tells one value given to a sandbox from the next, never kept anywhere
/// but in memory.
fn fingerprint(value: &str, expires: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (value, expires).hash(&mut h);
    h.finish()
}

fn provider_name(id: &str) -> &str {
    dine_proto::connectors::provider(id).map_or(id, |p| p.name.as_str())
}
