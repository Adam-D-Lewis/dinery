//! Connect Azure in one sign-in, with no client secret anywhere.
//!
//! The owner registers one multi-tenant Entra app for the fleet, once
//! (`scripts/azure-app.sh`), and adds dine's certificate to it: the control
//! plane made the certificate's key and never lets it go (`azure_cert`).
//! Then, for each account:
//!
//! 1. Connect Azure: dined answers Microsoft's sign-in address for the app
//!    (authorization code with PKCE), asking only to act as the person on
//!    Azure Resource Manager.
//! 2. The person signs in and consents; Microsoft makes the app's identity
//!    (a service principal) in their directory and sends the browser back
//!    with a code. dined trades it, signing with its certificate, for the
//!    person's own token, and lists the subscriptions and resource groups
//!    they may see. The token stays in dined's memory only.
//! 3. The person picks a scope and a role, shown in full. dined gives the
//!    app's identity that role there, as the person, forgets their token,
//!    and keeps the account. From then on dined mints the app's own
//!    hour-long tokens with its certificate, and sandboxes get only
//!    placeholders, as for every Azure account.
//!
//! Azure gives an app one identity per directory, so two accounts through
//! the same app in the same directory would each get both's roles: dine
//! refuses the second. Roles that may give out roles (Owner, User Access
//! Administrator) are refused, as an agent could raise its own access.

use super::aws_connect::{hashed, random_b64};
use super::{Daemon, now};
use crate::authz::Principal;
use crate::vault::Credential;
use dine_proto::Response;
use dine_proto::cloud::{
    AzureAppInfo, AzureAssignment, AzureConnect, AzureRole, AzureSubscription, CloudSpec,
};
use sha2::{Digest, Sha256};
use std::sync::{Arc, LazyLock, Mutex};

/// The owner's Entra apps, sealed among the control plane's secrets.
pub(super) const APPS: &str = "azure-apps";
/// How long the person has to sign in, and then to choose.
const FLOW_SECS: u64 = 15 * 60;
const MAX_FLOWS: usize = 64;
const MAX_OWN_FLOWS: usize = 4;
/// What dine asks to do as the person: Resource Manager, only.
const USER_SCOPE: &str = "https://management.azure.com/user_impersonation";
const ARM_DEFAULT: &str = "https://management.azure.com/.default";
const ROLES_API: &str = "2022-04-01";
/// The most subscriptions, and resource groups in each, a sign-in lists.
const MAX_SUBSCRIPTIONS: usize = 50;
const MAX_GROUPS: usize = 500;

/// The roles offered by name: Azure's built-in roles.
const PRESETS: &[(&str, &str, &str, &[&str])] = &[
    (
        "reader",
        "Reader",
        "See every resource in the scope and its settings; change nothing.",
        &["arm"],
    ),
    (
        "contributor",
        "Contributor",
        "Make, change and delete resources in the scope, including running code as the managed identities attached to them; cannot give roles.",
        &["arm"],
    ),
    (
        "storage-read",
        "Storage Blob Data Reader",
        "Read blobs in the scope's storage accounts.",
        &["arm", "storage"],
    ),
    (
        "storage-write",
        "Storage Blob Data Contributor",
        "Read, write and delete blobs in the scope's storage accounts.",
        &["arm", "storage"],
    ),
];

fn roles() -> Vec<AzureRole> {
    PRESETS
        .iter()
        .map(|(key, name, detail, resources)| AzureRole {
            key: (*key).into(),
            name: (*name).into(),
            detail: (*detail).into(),
            resources: resources.iter().map(|r| r.to_string()).collect(),
        })
        .collect()
}

/// One of the owner's apps, as kept.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct App {
    id: String,
    label: String,
    client_id: String,
    redirect_uri: String,
    /// `AppKey::to_value`.
    key: String,
}

enum Stage {
    SignIn,
    /// The code is being traded: taken, so it is traded once.
    Exchanging,
    Choose {
        /// The person's own Resource Manager token: memory only.
        token: String,
        until: u64,
        tenant: String,
        account: Option<String>,
        subscriptions: Vec<AzureSubscription>,
    },
    Connected(String),
    Removed(String),
    Failed(String),
}

struct Flow {
    id: String,
    /// SHA-256 of the state, hex.
    state: String,
    verifier: String,
    app: String,
    /// Where the person signs in: a directory, or `organizations`.
    tenant: String,
    redirect_uri: String,
    by: Principal,
    /// The person's prefix for the account's name.
    prefix: String,
    started: u64,
    remove: Option<String>,
    stage: Stage,
}

/// Flows in progress. Memory only: a person's token never reaches disk,
/// and a restart means signing in again.
static FLOWS: LazyLock<Mutex<Vec<Flow>>> = LazyLock::new(Mutex::default);

/// The flows, once those past their time are gone: a person's token is
/// dropped the moment its choice can no longer be made.
fn flows() -> std::sync::MutexGuard<'static, Vec<Flow>> {
    let mut flows = FLOWS.lock().unwrap();
    flows.retain(|f| now() < f.started + 2 * FLOW_SECS);
    for f in flows.iter_mut() {
        if matches!(&f.stage, Stage::Choose { until, .. } if now() >= *until) {
            f.stage =
                Stage::Failed("the sign-in ended before a role was given: start again".into());
        }
    }
    flows
}

/// Held while the list of the owner's apps is read, changed and written.
static APPS_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Held while a role is given and its account kept.
static GIVING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Begun with this, a `ConnectFinish` state is Connect Azure's.
pub(super) const STATE_PREFIX: &str = "az_";

/// A random (version 4) GUID, as a role assignment's name.
fn new_guid() -> anyhow::Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = data_encoding::HEXLOWER.encode(&b);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}

/// Resource Manager, or a stand-in's (`DINE_AZURE_ARM`, tests).
fn arm() -> String {
    std::env::var("DINE_AZURE_ARM")
        .unwrap_or_else(|_| "https://management.azure.com".into())
        .trim_end_matches('/')
        .to_owned()
}

/// A directory to sign in to: a GUID or a domain.
pub(super) fn tenant_ok(t: &str) -> bool {
    !t.is_empty()
        && t.len() <= 253
        && !t.starts_with('.')
        && !t.contains("..")
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
}

/// The claims of a token Microsoft just gave dine over TLS. They are read,
/// not trusted for anything Microsoft did not say to dine directly.
pub(super) fn claims(jwt: &str) -> Option<serde_json::Value> {
    let part = jwt.split('.').nth(1)?;
    let bytes = data_encoding::BASE64URL_NOPAD
        .decode(part.trim_end_matches('=').as_bytes())
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Whether `pattern` (an Azure action, `*` for any run of characters)
/// takes in `action`. Case does not matter.
fn action_matches(pattern: &str, action: &str) -> bool {
    let (p, a) = (pattern.to_ascii_lowercase(), action.to_ascii_lowercase());
    let parts: Vec<&str> = p.split('*').collect();
    if parts.len() == 1 {
        return p == a;
    }
    let mut rest = a.as_str();
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            let Some(r) = rest.strip_prefix(part) else {
                return false;
            };
            rest = r;
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            let Some(at) = rest.find(part) else {
                return false;
            };
            rest = &rest[at + part.len()..];
        }
    }
    true
}

/// The actions a role may not have: with any, an agent could give itself
/// or others more access than the person chose.
const ESCALATING: &[&str] = &[
    "Microsoft.Authorization/roleAssignments/write",
    "Microsoft.Authorization/roleDefinitions/write",
    "Microsoft.Authorization/elevateAccess/action",
    // Privileged Identity Management: role assignments by request.
    "Microsoft.Authorization/roleAssignmentScheduleRequests/write",
    "Microsoft.Authorization/roleEligibilityScheduleRequests/write",
    "Microsoft.Authorization/roleManagementPolicies/write",
    "Microsoft.ManagedIdentity/userAssignedIdentities/federatedIdentityCredentials/write",
];

/// The same, among a role's data actions.
const ESCALATING_DATA: &[&str] = &[
    "Microsoft.KeyVault/managedHsm/roleAssignments/write/action",
    "Microsoft.KeyVault/managedHsm/roleDefinitions/write/action",
];

/// The escalating action a role definition's `permissions` grant, if any.
/// A role whose permissions cannot be read is taken to escalate.
pub(super) fn escalates(permissions: &serde_json::Value) -> Option<&'static str> {
    let list = |v: &serde_json::Value, k: &str| -> Vec<String> {
        v[k].as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let Some(blocks) = permissions.as_array().filter(|b| !b.is_empty()) else {
        return Some("permissions dine could not read");
    };
    let grants = |allow: &str, deny: &str, action: &str| {
        blocks.iter().any(|b| {
            list(b, allow).iter().any(|p| action_matches(p, action))
                && !list(b, deny).iter().any(|p| action_matches(p, action))
        })
    };
    ESCALATING
        .iter()
        .copied()
        .find(|a| grants("actions", "notActions", a))
        .or_else(|| {
            ESCALATING_DATA
                .iter()
                .copied()
                .find(|a| grants("dataActions", "notDataActions", a))
        })
}

/// A request to Resource Manager or Entra only ever goes to https, or to
/// this machine for tests.
fn safe_url(url: &str) -> Result<(), String> {
    match crate::azure::https_or_local(url) {
        true => Ok(()),
        false => Err(format!("{url} is not https")),
    }
}

/// What Resource Manager said, as JSON, or why not, in words.
async fn arm_call(
    http: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    token: &str,
    body: Option<serde_json::Value>,
) -> Result<(u16, serde_json::Value), String> {
    safe_url(url)?;
    let mut req = http
        .request(method, url)
        .bearer_auth(token)
        .timeout(std::time::Duration::from_secs(20));
    if let Some(b) = body {
        req = req
            .header("content-type", "application/json")
            .body(b.to_string());
    }
    let r = req
        .send()
        .await
        .map_err(|_| "Azure Resource Manager could not be reached".to_owned())?;
    let status = r.status().as_u16();
    let bytes = crate::avatar::capped(r, 4 * 1024 * 1024)
        .await
        .ok_or_else(|| "Azure Resource Manager answered too much".to_owned())?;
    let v = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    Ok((status, v))
}

/// Resource Manager's error, in its own words (its code and message).
pub(super) fn arm_error(status: u16, v: &serde_json::Value) -> String {
    let e = &v["error"];
    match (e["code"].as_str(), e["message"].as_str()) {
        (Some(c), Some(m)) => format!("{c}: {}", m.chars().take(300).collect::<String>()),
        _ => format!("HTTP {status}"),
    }
}

/// Every item of a Resource Manager list, following its `nextLink` only
/// back to Resource Manager, for at most `max` items.
async fn arm_list(
    http: &reqwest::Client,
    first: String,
    token: &str,
    max: usize,
) -> Result<Vec<serde_json::Value>, String> {
    let base = format!("{}/", arm());
    let mut out = Vec::new();
    let mut next = Some(first);
    let mut pages = 0;
    while let Some(url) = next.take() {
        pages += 1;
        let (status, v) = arm_call(http, reqwest::Method::GET, &url, token, None).await?;
        if !(200..300).contains(&status) {
            return Err(arm_error(status, &v));
        }
        out.extend(v["value"].as_array().cloned().unwrap_or_default());
        next = v["nextLink"]
            .as_str()
            .filter(|n| n.starts_with(&base) && pages < 10 && out.len() < max)
            .map(str::to_owned);
    }
    out.truncate(max);
    Ok(out)
}

/// A name for an account, from its scope: `azure-<subscription's first
/// eight>[-<group>]`, lower case.
fn account_name(scope: &str) -> String {
    let p: Vec<&str> = scope.split('/').collect();
    let sub = p.get(2).map(|s| &s[..8.min(s.len())]).unwrap_or("account");
    let mut name = format!("azure-{sub}");
    if let Some(g) = p.get(4) {
        let g: String = g
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let g = g.trim_matches('-');
        if !g.is_empty() {
            name.push('-');
            name.push_str(&g[..g.len().min(40)]);
        }
    }
    name.trim_end_matches('-').to_owned()
}

impl Daemon {
    fn azure_db(&self) -> anyhow::Result<&Arc<crate::state::Db>> {
        self.db
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("cloud accounts are kept on the fleet's control plane"))
    }

    fn azure_apps(&self) -> anyhow::Result<Vec<App>> {
        Ok(self
            .azure_db()?
            .secret_get(APPS)?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default())
    }

    pub(super) fn azure_apps_reply(&self, p: &Principal) -> anyhow::Result<Response> {
        let scope = self.scope_of(p);
        let accounts: Vec<Credential> = self
            .vault
            .list()?
            .into_iter()
            .filter(|c| scope.sees(&c.name))
            .collect();
        let apps = self
            .azure_apps()?
            .into_iter()
            .map(|a| {
                let key = crate::azure_cert::AppKey::from_value(&a.key).ok();
                AzureAppInfo {
                    accounts: accounts
                        .iter()
                        .filter(|c| uses_app(c, &a.id))
                        .map(|c| c.name.clone())
                        .collect(),
                    cert_pem: key.as_ref().map(|k| k.cert_pem()).unwrap_or_default(),
                    thumbprint: key.as_ref().map(|k| k.thumbprint()).unwrap_or_default(),
                    expires: key.as_ref().map(|k| k.expires()).unwrap_or_default(),
                    id: a.id,
                    label: a.label,
                    client_id: a.client_id,
                    redirect_uri: a.redirect_uri,
                }
            })
            .collect();
        Ok(Response::AzureApps { apps })
    }

    /// `Request::AzureAppList`.
    pub(super) fn azure_app_list(&self, p: &Principal) -> anyhow::Result<Response> {
        self.azure_apps_reply(p)
    }

    /// `Request::AzureAppSet`.
    pub(super) async fn azure_app_set(
        &self,
        client_id: &str,
        label: Option<String>,
        redirect_uri: &str,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        fleet_owner(p)?;
        let client_id = client_id.trim().to_ascii_lowercase();
        if !dine_proto::cloud::guid(&client_id) {
            anyhow::bail!(
                "{client_id:?} is not an Entra app's client id (a GUID, the app's Application (client) ID)"
            );
        }
        let label = app_args(redirect_uri, label)?;
        self.azure_app_keep(&client_id, label, redirect_uri, None)
            .await?;
        self.azure_apps_reply(p)
    }

    /// Keeps app `client_id` (checked already): a known one gets the new
    /// address and name, a new one `key`, or a new certificate made now.
    /// The one way an app is kept, set by hand or made by Set up Azure.
    pub(super) async fn azure_app_keep(
        &self,
        client_id: &str,
        label: Option<String>,
        redirect_uri: &str,
        key: Option<crate::azure_cert::AppKey>,
    ) -> anyhow::Result<()> {
        let key = match key {
            Some(k) => Some(k),
            None if self.azure_apps()?.iter().any(|a| a.client_id == client_id) => None,
            None => Some(new_app_key(label.as_deref().unwrap_or("dine")).await?),
        };
        // Read, changed and written whole, one writer at a time.
        let _turn = APPS_TURN.lock().await;
        let mut apps = self.azure_apps()?;
        match apps.iter_mut().find(|a| a.client_id == client_id) {
            Some(a) => {
                a.redirect_uri = redirect_uri.to_owned();
                if let Some(l) = label {
                    a.label = l;
                }
            }
            None => {
                let label = label.unwrap_or_else(|| "dine".into());
                let key = key.ok_or_else(|| {
                    anyhow::anyhow!("the app was removed meanwhile; set it again")
                })?;
                let mut tail = [0u8; 4];
                getrandom::fill(&mut tail).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
                apps.push(App {
                    id: data_encoding::HEXLOWER.encode(&tail),
                    label,
                    client_id: client_id.to_owned(),
                    redirect_uri: redirect_uri.to_owned(),
                    key: key.to_value(),
                });
                tracing::info!(client_id = %client_id, thumbprint = %key.thumbprint(), "azure app added");
            }
        }
        self.azure_db()?
            .secret_put(APPS, &serde_json::to_string(&apps)?)?;
        Ok(())
    }

    /// `Request::AzureAppRemove`.
    pub(super) async fn azure_app_remove(
        &self,
        id: &str,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        fleet_owner(p)?;
        let _turn = APPS_TURN.lock().await;
        let mut apps = self.azure_apps()?;
        if !apps.iter().any(|a| a.id == id) {
            anyhow::bail!("no Entra app {id}");
        }
        let using: Vec<String> = self
            .vault
            .list()?
            .into_iter()
            .filter(|c| uses_app(c, id))
            .map(|c| c.name)
            .collect();
        if !using.is_empty() {
            anyhow::bail!(
                "the app still connects {}: disconnect them first",
                using.join(", ")
            );
        }
        apps.retain(|a| a.id != id);
        self.azure_db()?
            .secret_put(APPS, &serde_json::to_string(&apps)?)?;
        self.azure_apps_reply(p)
    }

    /// `Request::AzureConnectBegin`.
    pub(super) fn azure_connect_begin(
        &self,
        app: Option<&str>,
        tenant: Option<&str>,
        redirect_uri: Option<&str>,
        remove: Option<&str>,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let apps = self.azure_apps()?;
        let removing = match remove {
            None => None,
            Some(name) => {
                if !self.scope_of(p).sees(name) {
                    anyhow::bail!("no credential named {name}");
                }
                let c = self
                    .vault
                    .list()?
                    .into_iter()
                    .find(|c| c.name == name)
                    .ok_or_else(|| anyhow::anyhow!("no credential named {name}"))?;
                let Some(CloudSpec::Azure {
                    tenant_id,
                    connect: Some(conn),
                    ..
                }) = &c.cloud
                else {
                    anyhow::bail!("{name} was not made by Connect Azure");
                };
                self.azure_removable(name)?;
                Some((conn.app.clone(), tenant_id.clone()))
            }
        };
        let app = match (&removing, app) {
            (Some((id, _)), _) => apps.iter().find(|a| &a.id == id),
            (None, Some(id)) => apps.iter().find(|a| a.id == id),
            (None, None) => apps.first(),
        }
        .ok_or_else(|| match apps.is_empty() {
            true => anyhow::anyhow!(
                "Connect Azure needs the fleet's Entra app, registered once: run scripts/azure-app.sh (docs/cloud.md)"
            ),
            false => anyhow::anyhow!("no such Entra app: dine connect azure-app ls lists them"),
        })?;
        if let Some(r) = redirect_uri
            && r != app.redirect_uri
        {
            anyhow::bail!(
                "this app's address ({r}) is not the redirect URI set for the Entra app ({}); set the app again from this address",
                app.redirect_uri
            );
        }
        let tenant = match (&removing, tenant.map(str::trim).filter(|t| !t.is_empty())) {
            (Some((_, t)), _) => t.clone(),
            (None, Some(t)) if tenant_ok(t) => t.to_ascii_lowercase(),
            (None, Some(t)) => anyhow::bail!(
                "{t:?} is not a directory: its id (a GUID) or a domain such as example.onmicrosoft.com"
            ),
            (None, None) => "organizations".into(),
        };
        let state = format!("{STATE_PREFIX}{}", random_b64(32)?);
        let verifier = random_b64(32)?;
        let challenge = data_encoding::BASE64URL_NOPAD.encode(&Sha256::digest(verifier.as_bytes()));
        let id = random_b64(12)?;
        let mut q = form_urlencoded::Serializer::new(String::new());
        q.append_pair("client_id", &app.client_id)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", &app.redirect_uri)
            .append_pair("response_mode", "query")
            .append_pair("scope", USER_SCOPE)
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("prompt", "select_account");
        let url = format!(
            "{}/{tenant}/oauth2/v2.0/authorize?{}",
            crate::azure::authority().trim_end_matches('/'),
            q.finish()
        );
        let prefix = self
            .scope_of(p)
            .stored_name("")
            .map_err(anyhow::Error::msg)?;
        let mut flows = flows();
        // One person's flows make room only among their own.
        while flows.iter().filter(|f| &f.by == p).count() >= MAX_OWN_FLOWS {
            let oldest = flows
                .iter()
                .position(|f| &f.by == p)
                .expect("one of theirs");
            flows.remove(oldest);
        }
        if flows.len() >= MAX_FLOWS {
            anyhow::bail!("too many Azure sign-ins are open at once; try again in a few minutes");
        }
        flows.push(Flow {
            id: id.clone(),
            state: hashed(&state),
            verifier,
            app: app.id.clone(),
            tenant,
            redirect_uri: app.redirect_uri.clone(),
            by: p.clone(),
            prefix,
            started: now(),
            remove: remove.map(str::to_owned),
            stage: Stage::SignIn,
        });
        tracing::info!(app = %app.id, removing = remove.is_some(), "azure connect begin");
        Ok(Response::AzureConnectStart { id, url })
    }

    /// Whether `name` could be removed now: not granted to any sandbox.
    fn azure_removable(&self, name: &str) -> anyhow::Result<()> {
        let users: Vec<String> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .filter(|w| w.policy.credentials.iter().any(|c| c == name))
            .map(|w| w.id.to_string())
            .collect();
        if !users.is_empty() {
            anyhow::bail!(
                "{name} is granted to {}; revoke it there first",
                users.join(", ")
            );
        }
        Ok(())
    }

    /// Only the person who began a flow may go on with it; one begun at a
    /// machine itself (`dine connect azure`, finished in a browser) also
    /// the fleet's owner on one of their devices, never a signed-in person.
    fn azure_may(f: &Flow, p: &Principal) -> bool {
        &f.by == p || (f.by == Principal::Owner && matches!(p, Principal::Client(_)))
    }

    fn azure_state(f: &Flow) -> Response {
        let mut r = (String::new(), None, None, None, Vec::new(), Vec::new());
        r.0 = match &f.stage {
            Stage::SignIn if now() >= f.started + FLOW_SECS => {
                r.1 = Some("the sign-in took longer than 15 minutes: start again".into());
                "failed".into()
            }
            Stage::SignIn | Stage::Exchanging => "signin".into(),
            Stage::Choose {
                until,
                tenant,
                account,
                subscriptions,
                ..
            } => {
                if now() >= *until {
                    r.1 = Some("the sign-in ended before a role was given: start again".into());
                    "failed".into()
                } else {
                    r.2 = Some(tenant.clone());
                    r.3.clone_from(account);
                    r.4.clone_from(subscriptions);
                    r.5 = roles();
                    "choose".into()
                }
            }
            Stage::Connected(_) => "connected".into(),
            Stage::Removed(m) => {
                r.1 = Some(m.clone());
                "removed".into()
            }
            Stage::Failed(m) => {
                r.1 = Some(m.clone());
                "failed".into()
            }
        };
        Response::AzureConnectState {
            id: f.id.clone(),
            state: r.0,
            message: r.1,
            tenant: r.2,
            account: r.3,
            subscriptions: r.4,
            roles: r.5,
            credential: None,
        }
    }

    /// `Request::AzureConnectStatus`.
    pub(super) fn azure_connect_status(&self, id: &str, p: &Principal) -> anyhow::Result<Response> {
        let flows = flows();
        let f = flows
            .iter()
            .find(|f| f.id == id && Self::azure_may(f, p))
            .ok_or_else(|| anyhow::anyhow!("no Connect Azure {id}: start again"))?;
        let r = Self::azure_state(f);
        let name = match &f.stage {
            Stage::Connected(n) => Some(n.clone()),
            _ => None,
        };
        drop(flows);
        Ok(self.azure_with_credential(r, name.as_deref(), p))
    }

    fn azure_with_credential(&self, r: Response, name: Option<&str>, p: &Principal) -> Response {
        let Response::AzureConnectState {
            id,
            state,
            message,
            tenant,
            account,
            subscriptions,
            roles,
            ..
        } = r
        else {
            return r;
        };
        let scope = self.scope_of(p);
        let credential = name.and_then(|n| {
            self.vault
                .list()
                .ok()?
                .into_iter()
                .find(|c| c.name == n)
                .map(|c| Box::new(self.cred_info(c, &scope)))
        });
        Response::AzureConnectState {
            id,
            state,
            message,
            tenant,
            account,
            subscriptions,
            roles,
            credential,
        }
    }

    /// The service principal an Azure account mints with: the owner's app
    /// with dine's certificate, for an account Connect Azure made, else the
    /// client secret stored.
    pub(super) fn azure_principal(
        &self,
        c: &Credential,
        tenant_id: &str,
        client_id: &str,
    ) -> Result<crate::azure::ServicePrincipal, (String, bool)> {
        let auth = match &c.cloud {
            Some(CloudSpec::Azure {
                connect: Some(conn),
                ..
            }) => {
                let (app, key) = self
                    .azure_app(&conn.app)
                    .map_err(|e| (format!("{e:#}"), true))?;
                if c.value != app_ref(&app.id) || !app.client_id.eq_ignore_ascii_case(client_id) {
                    return Err(("the account is not the Entra app's any more".into(), true));
                }
                crate::azure::ClientAuth::Certificate(Arc::new(key))
            }
            _ => crate::azure::ClientAuth::Secret(c.value.clone()),
        };
        Ok(crate::azure::ServicePrincipal {
            authority: crate::azure::authority(),
            tenant: tenant_id.to_owned(),
            client_id: client_id.to_owned(),
            auth,
        })
    }

    fn azure_app(&self, id: &str) -> anyhow::Result<(App, crate::azure_cert::AppKey)> {
        let app = self
            .azure_apps()?
            .into_iter()
            .find(|a| a.id == id)
            .ok_or_else(|| anyhow::anyhow!("the Entra app was removed meanwhile"))?;
        let key = crate::azure_cert::AppKey::from_value(&app.key).map_err(anyhow::Error::msg)?;
        Ok((app, key))
    }

    /// `ConnectFinish` for a Connect Azure state: trades the code for the
    /// person's token and lists what they may give roles in, or, for a
    /// removal, deletes what dine made.
    pub(super) async fn azure_connect_code(
        &self,
        state: &str,
        code: &str,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let h = hashed(state);
        let (id, verifier, app_id, tenant, redirect_uri, remove) = {
            let mut flows = flows();
            let f = flows
                .iter_mut()
                .find(|f| {
                    matches!(f.stage, Stage::SignIn)
                        && now() < f.started + FLOW_SECS
                        && bool::from(subtle::ConstantTimeEq::ct_eq(
                            f.state.as_bytes(),
                            h.as_bytes(),
                        ))
                })
                .filter(|f| Self::azure_may(f, p))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "this Azure sign-in was not started here, or finished already; start again"
                    )
                })?;
            f.stage = Stage::Exchanging;
            (
                f.id.clone(),
                f.verifier.clone(),
                f.app.clone(),
                f.tenant.clone(),
                f.redirect_uri.clone(),
                f.remove.clone(),
            )
        };
        let outcome = self
            .azure_signed_in(
                &verifier,
                &app_id,
                &tenant,
                &redirect_uri,
                code,
                remove.as_deref(),
            )
            .await;
        let stage = match outcome {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(id = %id, "azure connect: {e:#}");
                Stage::Failed(format!("{e:#}"))
            }
        };
        let mut flows = flows();
        let f = flows
            .iter_mut()
            .find(|f| f.id == id)
            .ok_or_else(|| anyhow::anyhow!("no Connect Azure {id}: start again"))?;
        f.stage = stage;
        Ok(Self::azure_state(f))
    }

    /// `ConnectFinish` for a Connect Azure state that Microsoft turned
    /// down with `error` (its code only).
    pub(super) fn azure_connect_refused(
        &self,
        state: &str,
        error: &str,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let h = hashed(state);
        let mut flows = flows();
        let f = flows
            .iter_mut()
            .find(|f| {
                matches!(f.stage, Stage::SignIn)
                    && bool::from(subtle::ConstantTimeEq::ct_eq(
                        f.state.as_bytes(),
                        h.as_bytes(),
                    ))
            })
            .filter(|f| Self::azure_may(f, p))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "this Azure sign-in was not started here, or finished already; start again"
                )
            })?;
        f.stage = Stage::Failed(format!(
            "Microsoft did not sign you in ({error}). If your directory lets only its admins approve apps, an admin approves dine's app once, or signs in here"
        ));
        Ok(Self::azure_state(f))
    }

    async fn azure_signed_in(
        &self,
        verifier: &str,
        app_id: &str,
        tenant: &str,
        redirect_uri: &str,
        code: &str,
        remove: Option<&str>,
    ) -> anyhow::Result<Stage> {
        let (app, key) = self.azure_app(app_id)?;
        let sp = crate::azure::ServicePrincipal {
            authority: crate::azure::authority(),
            tenant: tenant.to_owned(),
            client_id: app.client_id.clone(),
            auth: crate::azure::ClientAuth::Certificate(Arc::new(key)),
        };
        let url = sp.token_url().map_err(anyhow::Error::msg)?;
        let body = {
            let mut form = form_urlencoded::Serializer::new(String::new());
            form.append_pair("grant_type", "authorization_code")
                .append_pair("code", code)
                .append_pair("redirect_uri", redirect_uri)
                .append_pair("code_verifier", verifier)
                .append_pair("scope", USER_SCOPE);
            crate::azure::client_auth(&mut form, &sp, &url, now())
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            form.finish()
        };
        let fresh = crate::oauth::token_request(&self.oauth_http, &url, body, now())
            .await
            .map_err(|e| anyhow::anyhow!("Microsoft did not sign you in: {e}"))?;
        let token = fresh.access_token;
        let c = claims(&token).unwrap_or_default();
        let tid = c["tid"].as_str().unwrap_or_default().to_ascii_lowercase();
        if !dine_proto::cloud::guid(&tid) {
            anyhow::bail!("Microsoft's answer named no directory");
        }
        // The token must be for this app and Resource Manager.
        let azp = c["appid"]
            .as_str()
            .or(c["azp"].as_str())
            .unwrap_or_default();
        if !azp.eq_ignore_ascii_case(&app.client_id) {
            anyhow::bail!("Microsoft's answer was for another app");
        }
        if tenant != "organizations" && dine_proto::cloud::guid(tenant) && tenant != tid {
            anyhow::bail!("you signed in to another directory than the one named");
        }
        let account = c["upn"]
            .as_str()
            .or(c["unique_name"].as_str())
            .or(c["email"].as_str())
            .filter(|a| a.len() <= 254 && !a.contains(char::is_control))
            .map(str::to_owned);
        if let Some(name) = remove {
            return self.azure_remove(name, &token, &tid).await;
        }
        let subs = arm_list(
            &self.oauth_http,
            format!("{}/subscriptions?api-version=2022-12-01", arm()),
            &token,
            MAX_SUBSCRIPTIONS,
        )
        .await
        .map_err(|e| anyhow::anyhow!("listing your subscriptions: {e}"))?;
        let mut subscriptions = Vec::new();
        for s in subs {
            let id = s["subscriptionId"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let theirs = s["tenantId"]
                .as_str()
                .is_none_or(|t| t.eq_ignore_ascii_case(&tid));
            if !dine_proto::cloud::guid(&id) || !theirs || s["state"].as_str() != Some("Enabled") {
                continue;
            }
            let groups = arm_list(
                &self.oauth_http,
                format!(
                    "{}/subscriptions/{id}/resourcegroups?api-version=2021-04-01",
                    arm()
                ),
                &token,
                MAX_GROUPS,
            )
            .await
            .unwrap_or_default()
            .iter()
            .filter_map(|g| g["name"].as_str().map(str::to_owned))
            .filter(|g| {
                dine_proto::cloud::azure_scope(&format!("/subscriptions/{id}/resourceGroups/{g}"))
            })
            .collect();
            subscriptions.push(AzureSubscription {
                name: s["displayName"]
                    .as_str()
                    .unwrap_or(&id)
                    .chars()
                    .take(120)
                    .collect(),
                id,
                groups,
            });
        }
        if subscriptions.is_empty() {
            anyhow::bail!(
                "this account sees no enabled subscription in its directory: sign in with one that does, or name the directory"
            );
        }
        Ok(Stage::Choose {
            token,
            until: fresh.expires.min(now() + FLOW_SECS),
            tenant: tid,
            account,
            subscriptions,
        })
    }

    /// The role definition `asked` names at `scope`: its id and name.
    /// Refused when it could give out roles.
    async fn azure_role(
        &self,
        token: &str,
        scope: &str,
        asked: &str,
    ) -> anyhow::Result<(String, String)> {
        let asked = asked.trim();
        let name = PRESETS
            .iter()
            .find(|(k, ..)| *k == asked)
            .map(|(_, n, ..)| *n)
            .unwrap_or(asked);
        let base = format!(
            "{}{scope}/providers/Microsoft.Authorization/roleDefinitions",
            arm()
        );
        let found = if dine_proto::cloud::guid(name) {
            let (status, v) = arm_call(
                &self.oauth_http,
                reqwest::Method::GET,
                &format!("{base}/{name}?api-version={ROLES_API}"),
                token,
                None,
            )
            .await
            .map_err(anyhow::Error::msg)?;
            if !(200..300).contains(&status) {
                anyhow::bail!("no role {name} at {scope}: {}", arm_error(status, &v));
            }
            Some(v)
        } else {
            let ok = !name.is_empty()
                && name.len() <= 128
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || " -_.()/".contains(c));
            if !ok {
                anyhow::bail!("{name:?} is not a role's name, such as Reader");
            }
            let url = {
                let mut q = form_urlencoded::Serializer::new(String::new());
                q.append_pair("api-version", ROLES_API)
                    .append_pair("$filter", &format!("roleName eq '{name}'"));
                format!("{base}?{}", q.finish())
            };
            arm_list(&self.oauth_http, url, token, 5)
                .await
                .map_err(anyhow::Error::msg)?
                .into_iter()
                .next()
        };
        let v = found.ok_or_else(|| anyhow::anyhow!("no role named {name:?} at {scope}"))?;
        let id = v["id"].as_str().unwrap_or_default().to_owned();
        let tail = id
            .rsplit_once("/providers/Microsoft.Authorization/roleDefinitions/")
            .map(|(_, g)| g)
            .unwrap_or_default();
        if !dine_proto::cloud::guid(tail) {
            anyhow::bail!("Azure answered no role definition for {name:?}");
        }
        let role = v["properties"]["roleName"]
            .as_str()
            .unwrap_or(name)
            .to_owned();
        if let Some(a) = escalates(&v["properties"]["permissions"]) {
            anyhow::bail!(
                "dine does not give {role}: it allows {a}, so an agent could give itself more access than you choose. Pick a role that cannot give roles"
            );
        }
        Ok((id, role))
    }

    /// `Request::AzureConnectFinish`.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn azure_connect_finish(
        &self,
        id: &str,
        scope: &str,
        role: &str,
        resources: &[String],
        label: Option<String>,
        tags: &[String],
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let tags = dine_proto::cred_tags(tags).map_err(anyhow::Error::msg)?;
        let label = dine_proto::cred_label(label).map_err(anyhow::Error::msg)?;
        // The person's token is taken out: used once, then gone.
        let (token, tenant, app_id, prefix, subs) = {
            let mut flows = flows();
            let f = flows
                .iter_mut()
                .find(|f| f.id == id && Self::azure_may(f, p))
                .ok_or_else(|| anyhow::anyhow!("no Connect Azure {id}: start again"))?;
            let Stage::Choose {
                token,
                until,
                tenant,
                subscriptions,
                ..
            } = &f.stage
            else {
                anyhow::bail!("Connect Azure {id} is not waiting for a choice");
            };
            if now() >= *until {
                anyhow::bail!("the sign-in ended before a role was given: start again");
            }
            // Only a scope the sign-in listed.
            let listed = subscriptions.iter().any(|s| {
                scope == format!("/subscriptions/{}", s.id)
                    || s.groups
                        .iter()
                        .any(|g| scope == format!("/subscriptions/{}/resourceGroups/{g}", s.id))
            });
            if !dine_proto::cloud::azure_scope(scope) || !listed {
                anyhow::bail!(
                    "{scope:?} is not a subscription or resource group the sign-in listed"
                );
            }
            let t = (
                token.clone(),
                tenant.clone(),
                f.app.clone(),
                f.prefix.clone(),
                subscriptions
                    .iter()
                    .map(|s| s.id.clone())
                    .collect::<Vec<_>>(),
            );
            f.stage = Stage::Failed("giving the role did not finish".into());
            t
        };
        let outcome = {
            // One at a time from the check for the directory to the account
            // kept, so two cannot both pass it.
            let _turn = GIVING.lock().await;
            self.azure_give(
                &token, &tenant, &app_id, &prefix, &subs, scope, role, resources, label, tags,
            )
            .await
        };
        drop(token);
        let stage = match &outcome {
            Ok(name) => Stage::Connected(name.clone()),
            Err(e) => {
                tracing::warn!(id = %id, "azure connect: {e:#}");
                Stage::Failed(format!("{e:#}"))
            }
        };
        let r = {
            let mut flows = flows();
            let f = flows
                .iter_mut()
                .find(|f| f.id == id)
                .ok_or_else(|| anyhow::anyhow!("no Connect Azure {id}: start again"))?;
            f.stage = stage;
            Self::azure_state(f)
        };
        if let Ok(name) = &outcome {
            self.mint_clouds(Some(std::slice::from_ref(name))).await;
        }
        Ok(self.azure_with_credential(r, outcome.ok().as_deref(), p))
    }

    #[allow(clippy::too_many_arguments)]
    async fn azure_give(
        &self,
        token: &str,
        tenant: &str,
        app_id: &str,
        prefix: &str,
        subs: &[String],
        scope: &str,
        role: &str,
        resources: &[String],
        label: Option<String>,
        tags: Vec<String>,
    ) -> anyhow::Result<String> {
        let (app, key) = self.azure_app(app_id)?;
        // Azure gives the app one identity per directory.
        let same: Vec<String> = self
            .vault
            .list()?
            .into_iter()
            .filter(|c| {
                matches!(&c.cloud, Some(CloudSpec::Azure { tenant_id, client_id, .. })
                    if tenant_id.eq_ignore_ascii_case(tenant) && client_id.eq_ignore_ascii_case(&app.client_id))
            })
            .map(|c| c.name)
            .collect();
        if !same.is_empty() {
            // Another person's account is not named to them.
            let who = match same.iter().all(|n| n.starts_with(prefix)) {
                true => same.join(", "),
                false => "another account".to_owned(),
            };
            anyhow::bail!(
                "{who} already reaches this directory through the same Entra app. Azure gives an app one identity per directory, so each account would get the other's roles too: disconnect it first, or connect through another app"
            );
        }
        let (role_id, role_name) = self.azure_role(token, scope, role).await?;
        let resources: Vec<String> = match resources.is_empty() {
            false => resources.to_vec(),
            true => PRESETS
                .iter()
                .find(|(k, ..)| *k == role.trim())
                .map(|(.., r)| r.iter().map(|x| x.to_string()).collect())
                .unwrap_or_else(|| vec!["arm".into()]),
        };
        // Kept as the resources' addresses, as every Azure account keeps them.
        let resources = resources
            .iter()
            .map(|k| {
                crate::azure::RESOURCES
                    .iter()
                    .find(|x| x.key == k.as_str())
                    .map(|x| x.ids[0].to_owned())
                    .ok_or_else(|| anyhow::anyhow!("{k:?} is not an Azure resource dine serves"))
            })
            .collect::<anyhow::Result<Vec<String>>>()?;
        // The app's own identity in the directory, from its own token.
        let sp = crate::azure::ServicePrincipal {
            authority: crate::azure::authority(),
            tenant: tenant.to_owned(),
            client_id: app.client_id.clone(),
            auth: crate::azure::ClientAuth::Certificate(Arc::new(key.clone())),
        };
        let own = crate::azure::mint_scope(&self.oauth_http, &sp, ARM_DEFAULT, now())
            .await
            .map_err(|e| anyhow::anyhow!("Azure did not let the app in to your directory: {e}"))?;
        let oc = claims(&own.access_token).unwrap_or_default();
        let oid = oc["oid"].as_str().unwrap_or_default().to_ascii_lowercase();
        let bound = oc["tid"]
            .as_str()
            .is_some_and(|t| t.eq_ignore_ascii_case(tenant))
            && oc["appid"]
                .as_str()
                .or(oc["azp"].as_str())
                .is_some_and(|a| a.eq_ignore_ascii_case(&app.client_id));
        if !dine_proto::cloud::guid(&oid) || !bound {
            anyhow::bail!("Azure's answer named no identity of the app in your directory");
        }
        // Roles the identity holds already (an account forgotten here, or
        // given by hand) would come with every token: none may be left.
        let mut held = Vec::new();
        for sub in subs {
            let url = {
                let mut q = form_urlencoded::Serializer::new(String::new());
                q.append_pair("api-version", ROLES_API)
                    .append_pair("$filter", &format!("principalId eq '{oid}'"));
                format!(
                    "{}/subscriptions/{sub}/providers/Microsoft.Authorization/roleAssignments?{}",
                    arm(),
                    q.finish()
                )
            };
            let found = arm_list(&self.oauth_http, url, token, 50)
                .await
                .map_err(|e| anyhow::anyhow!("reading the roles the app holds: {e}"))?;
            held.extend(
                found
                    .iter()
                    .filter(|a| {
                        a["properties"]["principalId"]
                            .as_str()
                            .is_some_and(|x| x.eq_ignore_ascii_case(&oid))
                    })
                    .filter_map(|a| a["id"].as_str().map(str::to_owned)),
            );
        }
        held.sort();
        held.dedup();
        if !held.is_empty() {
            anyhow::bail!(
                "the app's identity in this directory holds roles already, which agents would get too: remove them first (az role assignment delete --ids {})",
                held.join(" ")
            );
        }
        let assignment = format!(
            "{scope}/providers/Microsoft.Authorization/roleAssignments/{}",
            new_guid()?
        );
        let (status, v) = arm_call(
            &self.oauth_http,
            reqwest::Method::PUT,
            &format!("{}{assignment}?api-version={ROLES_API}", arm()),
            token,
            Some(serde_json::json!({
                "properties": {
                    "roleDefinitionId": role_id,
                    "principalId": oid,
                    "principalType": "ServicePrincipal",
                    "description": format!("dine: agents' access ({})", app.label),
                }
            })),
        )
        .await
        .map_err(anyhow::Error::msg)?;
        let made = match status {
            200..=299 => vec![AzureAssignment {
                id: assignment,
                scope: scope.to_owned(),
                role: role_name.clone(),
            }],
            // The identity has this role there already: nothing of dine's to remove later.
            409 if v["error"]["code"].as_str() == Some("RoleAssignmentExists") => Vec::new(),
            403 => anyhow::bail!(
                "you may not give roles at {scope}: that needs Owner, User Access Administrator or Role Based Access Control Administrator there ({})",
                arm_error(status, &v)
            ),
            _ => anyhow::bail!("Azure did not give the role: {}", arm_error(status, &v)),
        };
        let subscription = scope.split('/').nth(2).map(str::to_owned);
        let spec = CloudSpec::Azure {
            tenant_id: tenant.to_owned(),
            client_id: app.client_id.clone(),
            subscription_id: subscription,
            resources,
            connect: Some(AzureConnect {
                app: app.id.clone(),
                principal_id: oid,
                assignments: made,
                expires: key.expires(),
            }),
        };
        if let Some(why) = spec.problem() {
            anyhow::bail!(why);
        }
        let name = {
            let _turn = self.connecting.lock().unwrap();
            let taken: Vec<String> = self.vault.list()?.into_iter().map(|c| c.name).collect();
            let base = format!("{prefix}{}", account_name(scope));
            let name = (1..)
                .map(|n| match n {
                    1 => base.clone(),
                    n => format!("{base}-{n}"),
                })
                .find(|n| !taken.contains(n))
                .expect("a free name");
            self.vault.add(Credential {
                name: name.clone(),
                env: crate::vault::cloud_env(&spec).into(),
                value: app_ref(&app.id),
                grant_by_default: Some(false),
                cloud: Some(spec),
                stored: Some(now()),
                tags,
                label,
                ..Default::default()
            })?;
            name
        };
        tracing::info!(account = %name, role = %role_name, "azure connected");
        Ok(name)
    }

    /// Deletes the role assignments dine made for account `name`, as the
    /// person who signed in, then the account; says what stays in Azure.
    async fn azure_remove(&self, name: &str, token: &str, tid: &str) -> anyhow::Result<Stage> {
        let c = self
            .vault
            .list()?
            .into_iter()
            .find(|c| c.name == name)
            .ok_or_else(|| anyhow::anyhow!("{name} was removed meanwhile"))?;
        let Some(CloudSpec::Azure {
            tenant_id,
            client_id,
            connect: Some(conn),
            ..
        }) = &c.cloud
        else {
            anyhow::bail!("{name} was not made by Connect Azure");
        };
        if !tenant_id.eq_ignore_ascii_case(tid) {
            anyhow::bail!("you signed in to another directory than {name}'s");
        }
        self.azure_removable(name)?;
        let mut gone = Vec::new();
        for a in &conn.assignments {
            let url = format!("{}{}?api-version={ROLES_API}", arm(), a.id);
            let stop = |why: String, gone: &[String]| {
                let done = match gone.is_empty() {
                    true => "Nothing was removed".to_owned(),
                    false => format!("Removed {} already; the account is kept", gone.join(", ")),
                };
                anyhow::anyhow!(
                    "Azure did not remove {} at {}: {why}. {done}",
                    a.role,
                    a.scope
                )
            };
            // Only an assignment to the app's own identity is deleted.
            let (status, v) = arm_call(&self.oauth_http, reqwest::Method::GET, &url, token, None)
                .await
                .map_err(anyhow::Error::msg)?;
            match status {
                404 => {
                    gone.push(format!("{} at {} (gone already)", a.role, a.scope));
                    continue;
                }
                200..=299 => {}
                _ => return Err(stop(arm_error(status, &v), &gone)),
            }
            let of = v["properties"]["principalId"].as_str().unwrap_or_default();
            if !of.eq_ignore_ascii_case(&conn.principal_id) {
                return Err(stop("it is not the app's role assignment".into(), &gone));
            }
            let (status, v) =
                arm_call(&self.oauth_http, reqwest::Method::DELETE, &url, token, None)
                    .await
                    .map_err(anyhow::Error::msg)?;
            match status {
                200..=299 | 404 => gone.push(format!("{} at {}", a.role, a.scope)),
                _ => return Err(stop(arm_error(status, &v), &gone)),
            }
        }
        self.vault.remove(name)?;
        tracing::info!(account = %name, "azure disconnected, its roles removed");
        let removed = match gone.is_empty() {
            true => "No role of dine's was left to remove.".to_owned(),
            false => format!("Removed {}.", gone.join(", ")),
        };
        Ok(Stage::Removed(format!(
            "{removed} Disconnected {name}. Stays in Azure: the app's identity in your directory (Enterprise applications, application id {client_id}), which holds no role now; delete it there to remove dine's app entirely."
        )))
    }
}

/// What an account Connect Azure made keeps as its value: which of the
/// owner's apps it goes through. The app's key is kept once, with the app.
fn app_ref(id: &str) -> String {
    format!("azure-app:{id}")
}

/// A new certificate and key for an app named `label`.
pub(super) async fn new_app_key(label: &str) -> anyhow::Result<crate::azure_cert::AppKey> {
    let name = format!("dine ({label})");
    let at = now();
    tokio::task::spawn_blocking(move || crate::azure_cert::AppKey::new(&name, at)).await?
}

/// An app's redirect address and name, checked: the address must be the
/// dine app's /connectors/callback over https. The name, trimmed, if any.
pub(super) fn app_args(
    redirect_uri: &str,
    label: Option<String>,
) -> anyhow::Result<Option<String>> {
    let ok_uri = reqwest::Url::parse(redirect_uri).is_ok_and(|u| {
        (u.scheme() == "https" || (u.scheme() == "http" && u.host_str() == Some("localhost")))
            && u.path() == "/connectors/callback"
            && u.query().is_none()
            && u.fragment().is_none()
            && u.username().is_empty()
            && u.password().is_none()
    });
    if !ok_uri {
        anyhow::bail!(
            "{redirect_uri:?} is not the app's address ending in /connectors/callback (https)"
        );
    }
    let label = label.map(|l| l.trim().to_owned()).filter(|l| !l.is_empty());
    if label
        .as_ref()
        .is_some_and(|l| l.chars().count() > 80 || l.chars().any(char::is_control))
    {
        anyhow::bail!("an app's name is at most 80 characters on one line");
    }
    Ok(label)
}

/// The fleet's Entra app decides whose identity every directory gives
/// roles to: only the fleet's owner, at a machine or on one of their
/// devices, sets or removes it, not a person with the owner role.
pub(super) fn fleet_owner(p: &Principal) -> anyhow::Result<()> {
    match p {
        Principal::Owner | Principal::Client(_) => Ok(()),
        _ => anyhow::bail!("only the fleet's owner sets the fleet's Entra app"),
    }
}

/// Whether credential `c` reaches Azure through the owner's app `id`.
fn uses_app(c: &Credential, id: &str) -> bool {
    matches!(&c.cloud, Some(CloudSpec::Azure { connect: Some(x), .. }) if x.app == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards_take_in_actions_whatever_their_case() {
        assert!(action_matches(
            "*",
            "Microsoft.Authorization/roleAssignments/write"
        ));
        assert!(action_matches(
            "microsoft.authorization/*",
            "Microsoft.Authorization/roleAssignments/write"
        ));
        assert!(action_matches(
            "Microsoft.Authorization/*/Write",
            "Microsoft.Authorization/roleAssignments/write"
        ));
        assert!(!action_matches(
            "*/read",
            "Microsoft.Authorization/roleAssignments/write"
        ));
        assert!(!action_matches(
            "Microsoft.Storage/*",
            "Microsoft.Authorization/x/write"
        ));
    }

    #[test]
    fn roles_that_can_give_roles_escalate_and_contributor_does_not() {
        let owner = serde_json::json!([{ "actions": ["*"], "notActions": [] }]);
        assert!(escalates(&owner).is_some());
        let contributor = serde_json::json!([{
            "actions": ["*"],
            "notActions": [
                "Microsoft.Authorization/*/Delete",
                "Microsoft.Authorization/*/Write",
                "Microsoft.Authorization/elevateAccess/Action",
                "Microsoft.Blueprint/blueprintAssignments/write",
                "Microsoft.ManagedIdentity/userAssignedIdentities/federatedIdentityCredentials/write"
            ]
        }]);
        assert_eq!(escalates(&contributor), None);
        let reader = serde_json::json!([{ "actions": ["*/read"], "notActions": [] }]);
        assert_eq!(escalates(&reader), None);
        let uaa = serde_json::json!([{ "actions": ["*/read", "Microsoft.Authorization/*"], "notActions": [] }]);
        assert!(escalates(&uaa).is_some());
    }

    #[test]
    fn requests_for_roles_and_data_roles_that_give_access_escalate_too() {
        let pim = serde_json::json!([{ "actions": ["Microsoft.Authorization/roleAssignmentScheduleRequests/*"] }]);
        assert!(escalates(&pim).is_some());
        let hsm = serde_json::json!([{
            "actions": [],
            "dataActions": ["Microsoft.KeyVault/managedHsm/*"],
            "notDataActions": []
        }]);
        assert!(escalates(&hsm).is_some());
        let blobs = serde_json::json!([{
            "actions": ["Microsoft.Storage/storageAccounts/blobServices/containers/read"],
            "dataActions": ["Microsoft.Storage/storageAccounts/blobServices/containers/blobs/*"]
        }]);
        assert_eq!(escalates(&blobs), None);
        // Permissions dine cannot read are not taken on trust.
        assert!(escalates(&serde_json::Value::Null).is_some());
        assert!(escalates(&serde_json::json!([])).is_some());
    }

    #[test]
    fn only_the_fleets_owner_sets_the_fleets_app() {
        assert!(fleet_owner(&Principal::Owner).is_ok());
        let someone = Principal::User {
            email: "bob@example.com".into(),
            role: dine_proto::profile::Role::Owner,
        };
        assert!(fleet_owner(&someone).is_err());
        assert!(fleet_owner(&Principal::LanOpen).is_err());
    }

    #[test]
    fn a_flow_begun_at_the_machine_goes_on_only_with_its_owner() {
        let flow = |by: Principal| Flow {
            id: "f".into(),
            state: String::new(),
            verifier: String::new(),
            app: "a".into(),
            tenant: "organizations".into(),
            redirect_uri: String::new(),
            by,
            prefix: String::new(),
            started: 0,
            remove: None,
            stage: Stage::SignIn,
        };
        let someone = Principal::User {
            email: "bob@example.com".into(),
            role: dine_proto::profile::Role::Member,
        };
        assert!(Daemon::azure_may(
            &flow(Principal::Owner),
            &Principal::Owner
        ));
        assert!(!Daemon::azure_may(&flow(Principal::Owner), &someone));
        assert!(!Daemon::azure_may(
            &flow(Principal::Owner),
            &Principal::LanOpen
        ));
        assert!(Daemon::azure_may(&flow(someone.clone()), &someone));
        assert!(!Daemon::azure_may(&flow(someone), &Principal::Owner));
    }

    #[test]
    fn an_account_is_named_by_its_subscription_and_group() {
        assert_eq!(
            account_name("/subscriptions/0a1b2c3d-0000-0000-0000-000000000003"),
            "azure-0a1b2c3d"
        );
        assert_eq!(
            account_name(
                "/subscriptions/0a1b2c3d-0000-0000-0000-000000000003/resourceGroups/My_Agents(1)"
            ),
            "azure-0a1b2c3d-my-agents-1"
        );
    }

    #[test]
    fn a_new_guid_is_a_version_4_guid() {
        let g = new_guid().unwrap();
        assert!(dine_proto::cloud::guid(&g), "{g}");
        assert_eq!(&g[14..15], "4");
        assert_ne!(g, new_guid().unwrap());
    }
}
