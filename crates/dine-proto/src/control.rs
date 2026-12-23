//! What a worker and the fleet's control plane say to each other. The
//! control plane holds the fleet's state; workers run sandboxes and ask it
//! for what each needs, when it needs it.

use crate::profile::Role;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// What a machine's old state holds, piece by piece: `kind:name` (such as
/// `credential:github` or `schedule:nightly`) to a SHA-256 of its contents.
/// The control plane sends back the one it computed from what it stored;
/// the old machine lets go of its copy only when it matches its own.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Manifest(pub BTreeMap<String, String>);

impl Manifest {
    /// How many pieces of each kind, as "7 credential, 1 schedule".
    pub fn summary(&self) -> String {
        let mut n: BTreeMap<&str, usize> = BTreeMap::new();
        for k in self.0.keys() {
            *n.entry(k.split(':').next().unwrap_or(k)).or_default() += 1;
        }
        match n.is_empty() {
            true => "nothing".into(),
            false => n
                .iter()
                .map(|(k, v)| format!("{v} {k}"))
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    /// The first piece of `self` that `other` lacks or holds otherwise.
    pub fn first_missing_from(&self, other: &Manifest) -> Option<String> {
        self.0.iter().find_map(|(k, h)| match other.0.get(k) {
            None => Some(format!("{k} is missing")),
            Some(o) if o != h => Some(format!("{k} differs")),
            Some(_) => None,
        })
    }

    /// Where `self` and `other` disagree, if anywhere.
    pub fn mismatch(&self, other: &Manifest) -> Option<String> {
        self.first_missing_from(other)
            .or_else(|| other.first_missing_from(self).map(|m| format!("{m} here")))
    }
}

/// Who asked a worker for something it passes on to the control plane. The
/// control plane checks the request again with these rights.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "as", rename_all = "snake_case")]
pub enum Forwarded {
    /// The owner at the worker's own Unix socket.
    Owner,
    /// A device of the fleet, by its key.
    Device { key: String },
    /// The worker's `--lan-open` port with nobody signed in.
    LanOpen,
    /// A person the worker's sign-in proxy named.
    User { email: String, role: Role },
}

/// Text that holds secret values (credentials, a machine's old state).
/// Never shown in logs: its `Debug` prints only its length.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Secret({} bytes)", self.0.len())
    }
}

/// What a worker says of a scheduled run it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunReport {
    pub status: crate::schedule::RunStatus,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub answer: Option<String>,
    #[serde(default)]
    pub output: Option<String>,
}

/// Something found while importing a machine's state from before the
/// control plane: both versions were kept, the other under `kept_as`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportConflict {
    pub id: i64,
    /// The machine the other version came from.
    pub machine: String,
    /// `credential`, `connector_client`, `smtp_password` or `pi_models`.
    pub kind: String,
    pub name: String,
    pub kept_as: String,
    pub detail: String,
    pub at_ms: u64,
}

/// How the fleet's control plane is, as one machine sees it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Status {
    /// The control plane's id and name.
    pub id: String,
    pub name: String,
    /// Whether the machine asked is the control plane.
    pub here: bool,
    /// Whether the machine asked reached it just now.
    pub reachable: bool,
    /// Why not, when it did not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// On the control plane: whether systemd gave the database key
    /// (`LoadCredential=`), else it came from the key file.
    #[serde(default)]
    pub key_from_systemd: bool,
    /// Machines whose old state is not imported yet, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_imported: Vec<String>,
    /// Conflicts the import kept both ways, for the owner to look at.
    #[serde(default)]
    pub conflicts: usize,
    /// On the control plane: each machine whose old state could not be
    /// taken over, as "name: why". That machine keeps all of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub import_errors: Vec<String>,
}

/// The ops a device signs before sending them to a machine: the requests
/// that give a sandbox credentials or Chrome profiles, and every request
/// that changes the fleet's state on the control plane (its credentials and
/// their hosts, connectors, people, profile, schedules and workflows), lets
/// a device in, removes a key or moves the control plane. A worker passes
/// the signature on to the control plane, which grants or changes only what
/// it proves: a worker cannot sign it, so it cannot ask any of it for
/// anyone (docs/security-model.md).
pub const SIGNED_OPS: &[&str] = &[
    "new",
    "update_policy",
    "chrome_profile_sign_in",
    "db_test",
    // Credentials and where they go.
    "cred_add",
    "cred_remove",
    "cred_default",
    "cred_tags",
    "cred_rename",
    "cred_set_value",
    "ssh_key_add",
    "ssh_key_hosts",
    "kube_add",
    "kube_limits",
    "cloud_add",
    "db_add",
    "db_guard",
    "cred_plugin_add",
    "ssh_key_pin",
    "ssh_key_unpin",
    "cred_add_oauth",
    "transcript_delete",
    // Chrome profiles and connectors.
    "chrome_profile_import",
    "chrome_profile_set",
    "chrome_profile_remove",
    "connector_client_set",
    "connector_client_rename",
    "connector_client_remove",
    "connect_begin",
    "connect_finish",
    "chatgpt_connect_begin",
    "chatgpt_connect_finish",
    "github_app_begin",
    "github_installed",
    "aws_connect_begin",
    "azure_app_set",
    "azure_setup_begin",
    "azure_setup_cancel",
    "azure_app_remove",
    "azure_connect_begin",
    "azure_connect_finish",
    "aws_template_set",
    "token_connect",
    "connection_rename",
    "github_limits",
    // The profile, people, defaults, schedules and workflows.
    "profile_update",
    "net_default_set",
    "schedule_save",
    "schedule_delete",
    "schedule_pause",
    "schedule_run_now",
    "agent_def_save",
    "agent_def_remove",
    "agent_def_start",
    "notify_set",
    "smtp_set",
    "voice_set",
    "voice_prefs_set",
    "conflict_dismiss",
    // Every machine's network audit log, read through one of them.
    "net_audit",
    // What a worker reads of the fleet's state on the control plane.
    "transcript_list",
    "transcript_get",
    "transcript_read",
    "cred_list",
    "cred_check",
    "ssh_use_list",
    "github_repos",
    "github_feed",
    "github_pull",
    "github_usage",
    "chrome_profile_list",
    "chrome_profile_save",
    "connector_list",
    "aws_connect_status",
    "azure_app_list",
    "azure_setup_status",
    "azure_connect_status",
    "profile_get",
    "profile_blob",
    "profile_upload",
    "schedule_list",
    "agent_def_list",
    "notify_get",
    "smtp_test",
    "voice_get",
    "avatar",
    "user_avatar",
    "conflict_list",
    "devices",
    "propose",
    "machine_settings_set",
    // Who is in the fleet.
    "pair_decide",
    "revoke",
];

/// The key a signed request's signature sits under, beside `op`.
pub const SIGNED_FIELD: &str = "signed";

/// A device's signature on one request it sent a machine. The control
/// plane checks it with the device's key from the fleet log; the machine
/// that passes it on cannot forge or change it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    /// The device's public key (a client of the fleet).
    pub key: String,
    /// When it was signed, Unix milliseconds.
    pub at_ms: u64,
    /// Random, so one signature is used once.
    pub nonce: String,
    /// The person a sign-in gateway signed for, by email.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_user: Option<String>,
    /// Ed25519, hex, over [`signed_message`].
    pub sig: String,
}

/// What a signature covers: the machine it was sent to, when, its nonce,
/// the person, and the request itself in [`canonical`] form.
pub fn signed_message(
    machine: &str,
    at_ms: u64,
    nonce: &str,
    as_user: Option<&str>,
    request: &str,
) -> Vec<u8> {
    format!(
        "dine-signed-request/1\0{machine}\0{at_ms}\0{nonce}\0{}\0{request}",
        as_user.unwrap_or("")
    )
    .into_bytes()
}

/// `v` as JSON with every object's keys sorted, so signer and checker
/// agree on the bytes whatever order a parser kept.
pub fn canonical(v: &serde_json::Value) -> String {
    use serde_json::Value;
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let body: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_default(),
                        canonical(&m[k])
                    )
                })
                .collect();
            format!("{{{}}}", body.join(","))
        }
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        other => other.to_string(),
    }
}

/// Why a worker's sandbox may hold credentials, handed to the control
/// plane with the worker's ask (`Request::CpCredentials`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum GrantProof {
    /// A device's (or sign-in gateway's) signed request, `request` being
    /// the exact canonical text it signed.
    Signed {
        signature: Signature,
        request: String,
    },
    /// A run the control plane itself started on this worker.
    Run { run: String },
    /// A child a sandbox of this worker started with `dine new`.
    Delegated { parent: crate::WorkspaceId },
}

/// One sandbox's grants as a worker reports them once, after the upgrade
/// that brought the ledger (`Request::CpGrantImport`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedGrant {
    pub workspace: crate::WorkspaceId,
    pub credentials: Vec<String>,
    /// Chrome profile ids.
    #[serde(default)]
    pub chrome: Vec<String>,
}

/// Signs `req` (a request as JSON) for `machine` when its op grants
/// (`SIGNED_OPS`), adding the signature beside `op`: `sign` makes the
/// Ed25519 signature of the bytes it is given with the key named `key`.
/// Returns whether it signed. Devices and the sign-in gateway both use it.
pub fn sign_request(
    req: &mut serde_json::Value,
    machine: &str,
    as_user: Option<&str>,
    at_ms: u64,
    nonce: String,
    key: String,
    sign: impl FnOnce(&[u8]) -> [u8; 64],
) -> bool {
    let Some(obj) = req.as_object_mut() else {
        return false;
    };
    if !obj
        .get("op")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|op| SIGNED_OPS.contains(&op))
    {
        return false;
    }
    obj.remove(SIGNED_FIELD);
    let text = canonical(req);
    let msg = signed_message(machine, at_ms, &nonce, as_user, &text);
    let s = Signature {
        key,
        at_ms,
        nonce,
        as_user: as_user.map(str::to_owned),
        sig: data_encoding::HEXLOWER.encode(&sign(&msg)),
    };
    if let Some(obj) = req.as_object_mut() {
        obj.insert(
            SIGNED_FIELD.into(),
            serde_json::to_value(s).expect("a signature serializes"),
        );
    }
    true
}
