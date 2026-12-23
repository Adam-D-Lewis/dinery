//! The grant ledger: which credentials and Chrome profiles each sandbox on
//! each worker may hold, kept on the control plane. A worker gets the
//! values of a sandbox's credentials only when the ledger says that sandbox
//! on that machine holds them, so a compromised worker reads only what its
//! own sandboxes were granted, never the rest of the fleet's.
//!
//! A grant is opened only with a proof the worker cannot make itself
//! (`GrantProof`): a request a device of the fleet signed with its own key
//! (`sign`, checked by `verify`), a run the control plane started there
//! (`Offer`), or a child of a sandbox there that may start children.
//! Every grant, refusal and handout goes into the audit log.

use dine_proto::WorkspaceId;
use dine_proto::control::{GrantProof, SIGNED_FIELD, Signature, canonical};
use iroh::{PublicKey, SecretKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// How old (or how far ahead) a signature may be.
pub const SIGNED_WINDOW_MS: u64 = 10 * 60 * 1000;

/// How long an offer for a run the control plane started is open.
pub const OFFER_MS: u64 = 15 * 60 * 1000;

/// The most audit entries kept: the newest.
pub const MAX_AUDIT: usize = 2000;

/// Where the control plane keeps the ledger (a database document).
pub const DOC: &str = "grant-ledger";

/// Signs `req` (a request as JSON) for `machine` with a device's key, when
/// it is one that grants (`SIGNED_OPS`); anything else is left as it is.
/// `as_user` is the person a sign-in gateway sends it for. Returns
/// whether it signed.
pub fn sign(key: &SecretKey, machine: &str, as_user: Option<&str>, req: &mut Value) -> bool {
    let mut n = [0u8; 16];
    getrandom::fill(&mut n).expect("the OS has randomness");
    dine_proto::control::sign_request(
        req,
        machine,
        as_user,
        crate::daemon::now_ms(),
        data_encoding::HEXLOWER.encode(&n),
        key.public().to_string(),
        |m| key.sign(m).to_bytes(),
    )
}

/// A signed request's proof, as the machine it reached passes it on: the
/// signature, and the request without it in the form it was signed.
pub fn proof_of(req: &Value) -> Option<GrantProof> {
    let inner = match req.get("op").and_then(Value::as_str) {
        Some("as_user") => req.get("request")?,
        _ => req,
    };
    let signature: Signature = serde_json::from_value(inner.get(SIGNED_FIELD)?.clone()).ok()?;
    let mut bare = inner.clone();
    bare.as_object_mut()?.remove(SIGNED_FIELD);
    Some(GrantProof::Signed {
        signature,
        request: canonical(&bare),
    })
}

/// What a checked signature says: who signed, for whom, and what.
#[derive(Debug)]
pub struct Verified {
    pub key: PublicKey,
    pub as_user: Option<String>,
    pub nonce: String,
    pub request: dine_proto::Request,
}

/// Checks a signed request for `machine` (the worker passing it on, by
/// key) at `now_ms`: the signature by `signature.key` over exactly this
/// request, for this machine, signed within `SIGNED_WINDOW_MS`. Whether
/// the key is a device of the fleet and the nonce unused is the caller's.
pub fn verify(
    signature: &Signature,
    request: &str,
    machine: &str,
    now_ms: u64,
) -> Result<Verified, String> {
    let (key, request) = verify_signature(signature, request, machine)?;
    if signature.at_ms.abs_diff(now_ms) > SIGNED_WINDOW_MS {
        return Err(
            "the signed request is too old (or its clock is off by over 10 minutes)".into(),
        );
    }
    if signature.nonce.len() < 16 {
        return Err("the signature has no nonce".into());
    }
    Ok(Verified {
        key,
        as_user: signature.as_user.clone(),
        nonce: signature.nonce.clone(),
        request,
    })
}

/// The key that signed `request` for `machine`, and the request, whenever
/// it was signed: `verify` without the time window, for a signature kept
/// in the fleet log (`crate::fleet`), checked long after it was made.
pub fn verify_signature(
    signature: &Signature,
    request: &str,
    machine: &str,
) -> Result<(PublicKey, dine_proto::Request), String> {
    let key: PublicKey = signature
        .key
        .parse()
        .map_err(|_| "the signature names no key".to_owned())?;
    let bytes = data_encoding::HEXLOWER
        .decode(signature.sig.as_bytes())
        .ok()
        .and_then(|b| <[u8; 64]>::try_from(b).ok())
        .ok_or("the signature is not one")?;
    let msg = dine_proto::control::signed_message(
        machine,
        signature.at_ms,
        &signature.nonce,
        signature.as_user.as_deref(),
        request,
    );
    key.verify(&msg, &iroh::Signature::from_bytes(&bytes))
        .map_err(|_| "the signature does not match the request or the machine".to_owned())?;
    let request = serde_json::from_str(request).map_err(|e| format!("the signed request: {e}"))?;
    Ok((key, request))
}

/// What a proof lets one sandbox hold.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Allowance {
    pub credentials: BTreeSet<String>,
    /// Credentials it may hold with approval (`Policy::ask`): never handed
    /// to the worker, only asked for one use at a time.
    #[serde(default)]
    pub ask: BTreeSet<String>,
    /// Chrome profile ids.
    pub chrome: BTreeSet<String>,
    /// The person whose rights it was granted with: an email, `None` the
    /// fleet's owner.
    pub person: Option<String>,
    /// Who asked, in words, for the audit log.
    pub asked_by: String,
    /// How many levels of children the sandbox may start.
    pub delegate: u8,
    /// The sandbox it is for, when the proof names one (a grant to a
    /// sandbox that exists); `None`: whichever new sandbox the worker made.
    pub workspace: Option<WorkspaceId>,
}

/// One sandbox's grants on one machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub credentials: BTreeSet<String>,
    /// Granted with approval: no value is ever handed for these; the
    /// control plane does each use its owner approves.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub ask: BTreeSet<String>,
    /// The sandbox as it was made (`Workspace::born`), as its worker said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub born: Option<String>,
    #[serde(default)]
    pub chrome: BTreeSet<String>,
    #[serde(default)]
    pub person: Option<String>,
    pub asked_by: String,
    #[serde(default)]
    pub delegate: u8,
    pub at_ms: u64,
    /// Reported by the worker once at the upgrade, not proved.
    #[serde(default)]
    pub imported: bool,
}

/// A run the control plane started on a machine, open for one sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub machine: String,
    pub allowance: Allowance,
    pub until_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub at_ms: u64,
    /// The machine, by key.
    pub machine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceId>,
    /// `granted`, `refused`, `handed`, `narrowed`, `imported`.
    pub what: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<String>,
    pub detail: String,
}

/// The whole ledger, as the control plane keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    /// By machine key, then sandbox.
    #[serde(default)]
    pub rows: BTreeMap<String, BTreeMap<WorkspaceId, Row>>,
    /// Nonces of signatures used, with when they expire.
    #[serde(default)]
    pub nonces: BTreeMap<String, u64>,
    /// By run id.
    #[serde(default)]
    pub offers: BTreeMap<String, Offer>,
    /// Machines that may still report their sandboxes' grants once:
    /// those of the fleet when the ledger began.
    #[serde(default)]
    pub may_import: BTreeSet<String>,
    /// Whether the ledger was begun (`may_import` filled).
    #[serde(default)]
    pub begun: bool,
    #[serde(default)]
    pub audit: Vec<AuditEntry>,
}

impl Ledger {
    /// At its first start with a ledger: the machines then in the fleet
    /// may each report their sandboxes once.
    pub fn begin(&mut self, machines: impl IntoIterator<Item = String>) {
        if !self.begun {
            self.begun = true;
            self.may_import = machines.into_iter().collect();
        }
    }

    pub fn row(&self, machine: &str, w: &WorkspaceId) -> Option<&Row> {
        self.rows.get(machine)?.get(w)
    }

    /// Whether any sandbox of `machine` holds `credential`.
    /// Every sandbox on another machine granted `credential`, as (machine,
    /// sandbox).
    pub fn holders(&self, credential: &str) -> Vec<(String, WorkspaceId)> {
        self.rows
            .iter()
            .flat_map(|(m, ws)| {
                ws.iter()
                    .filter(|(_, r)| r.credentials.contains(credential))
                    .map(move |(w, _)| (m.clone(), w.clone()))
            })
            .collect()
    }

    pub fn machine_holds(&self, machine: &str, credential: &str) -> bool {
        self.rows
            .get(machine)
            .is_some_and(|ws| ws.values().any(|r| r.credentials.contains(credential)))
    }

    /// Takes a signature's nonce, once. `false`: it was used.
    pub fn use_nonce(&mut self, nonce: &str, now_ms: u64) -> bool {
        self.nonces.retain(|_, until| *until > now_ms);
        if self.nonces.contains_key(nonce) {
            return false;
        }
        self.nonces
            .insert(nonce.to_owned(), now_ms + 2 * SIGNED_WINDOW_MS);
        true
    }

    /// Takes the offer for `run` on `machine`, once.
    pub fn take_offer(&mut self, run: &str, machine: &str, now_ms: u64) -> Option<Allowance> {
        self.offers.retain(|_, o| o.until_ms > now_ms);
        match self.offers.get(run) {
            Some(o) if o.machine == machine => self.offers.remove(run).map(|o| o.allowance),
            _ => None,
        }
    }

    /// Opens (or widens) `w`'s grants on `machine` with `asked` ∩ what
    /// `a` allows. Returns what it granted.
    pub fn open(
        &mut self,
        machine: &str,
        w: &WorkspaceId,
        asked: &[String],
        a: &Allowance,
        now_ms: u64,
    ) -> Vec<String> {
        self.open_asking(machine, w, asked, &[], a, now_ms)
    }

    /// `open`, also opening `ask` ∩ what `a` allows with approval.
    pub fn open_asking(
        &mut self,
        machine: &str,
        w: &WorkspaceId,
        asked: &[String],
        ask: &[String],
        a: &Allowance,
        now_ms: u64,
    ) -> Vec<String> {
        let granted: Vec<String> = asked
            .iter()
            .filter(|n| a.credentials.contains(*n))
            .cloned()
            .collect();
        let asking: Vec<String> = ask.iter().filter(|n| a.ask.contains(*n)).cloned().collect();
        let row = self
            .rows
            .entry(machine.to_owned())
            .or_default()
            .entry(w.clone())
            .or_insert_with(|| Row {
                person: a.person.clone(),
                asked_by: a.asked_by.clone(),
                delegate: a.delegate,
                at_ms: now_ms,
                ..Row::default()
            });
        row.credentials.extend(granted.iter().cloned());
        row.ask.extend(asking.iter().cloned());
        row.chrome.extend(a.chrome.iter().cloned());
        row.delegate = row.delegate.max(a.delegate);
        row.imported = false;
        let detail = format!("asked by {}", a.asked_by);
        self.log(now_ms, machine, Some(w), "granted", &granted, &detail);
        if !asking.is_empty() {
            let detail = format!("with approval, asked by {}", a.asked_by);
            self.log(now_ms, machine, Some(w), "granted", &asking, &detail);
        }
        granted
    }

    /// Keeps only `ask` of `w`'s grants with approval on `machine`.
    pub fn narrow_asking(&mut self, machine: &str, w: &WorkspaceId, ask: &[String], now_ms: u64) {
        let Some(row) = self.rows.get_mut(machine).and_then(|ws| ws.get_mut(w)) else {
            return;
        };
        let gone: Vec<String> = row
            .ask
            .iter()
            .filter(|c| !ask.contains(c))
            .cloned()
            .collect();
        row.ask.retain(|c| ask.contains(c));
        if !gone.is_empty() {
            self.log(
                now_ms,
                machine,
                Some(w),
                "narrowed",
                &gone,
                "no longer granted with approval",
            );
        }
    }

    /// The sandbox `w` on `machine` says it was made as `born`: a row of
    /// one made otherwise under that id is closed, so a new sandbox never
    /// inherits an older one's grants. A mark not given changes nothing.
    pub fn born_as(&mut self, machine: &str, w: &WorkspaceId, born: Option<&str>, now_ms: u64) {
        let Some(born) = born else { return };
        let stale = self
            .row(machine, w)
            .is_some_and(|r| r.born.as_deref().is_some_and(|b| b != born));
        if stale {
            self.close(machine, w, now_ms);
        }
        if let Some(row) = self.rows.get_mut(machine).and_then(|ws| ws.get_mut(w)) {
            row.born = Some(born.to_owned());
        }
    }

    /// `w` on `machine` is gone: its grants end.
    pub fn close(&mut self, machine: &str, w: &WorkspaceId, now_ms: u64) {
        if let Some(row) = self.rows.get_mut(machine).and_then(|ws| ws.remove(w)) {
            let names: Vec<String> = row.credentials.into_iter().chain(row.ask).collect();
            self.log(
                now_ms,
                machine,
                Some(w),
                "closed",
                &names,
                "the sandbox was removed",
            );
        }
    }

    /// Keeps only `names` of `w`'s grants on `machine`.
    pub fn narrow(&mut self, machine: &str, w: &WorkspaceId, names: &[String], now_ms: u64) {
        let Some(ws) = self.rows.get_mut(machine) else {
            return;
        };
        let Some(row) = ws.get_mut(w) else { return };
        let gone: Vec<String> = row
            .credentials
            .iter()
            .filter(|c| !names.contains(c))
            .cloned()
            .collect();
        row.credentials.retain(|c| names.contains(c));
        if !gone.is_empty() {
            self.log(
                now_ms,
                machine,
                Some(w),
                "narrowed",
                &gone,
                "no longer asked for",
            );
        }
    }

    /// `log`, unless the newest entry of this kind for this sandbox on this
    /// machine already says the same: a sandbox's credentials are handed
    /// again at every refresh, and that is not news.
    pub fn log_changed(
        &mut self,
        at_ms: u64,
        machine: &str,
        w: Option<&WorkspaceId>,
        what: &str,
        credentials: &[String],
        detail: &str,
    ) {
        let same = self
            .audit
            .iter()
            .rev()
            .find(|e| e.machine == machine && e.workspace.as_ref() == w && e.what == what)
            .is_some_and(|e| e.credentials == credentials);
        if !same {
            self.log(at_ms, machine, w, what, credentials, detail);
        }
    }

    pub fn log(
        &mut self,
        at_ms: u64,
        machine: &str,
        w: Option<&WorkspaceId>,
        what: &str,
        credentials: &[String],
        detail: &str,
    ) {
        self.audit.push(AuditEntry {
            at_ms,
            machine: machine.to_owned(),
            workspace: w.cloned(),
            what: what.to_owned(),
            credentials: credentials.to_vec(),
            detail: detail.to_owned(),
        });
        let over = self.audit.len().saturating_sub(MAX_AUDIT);
        self.audit.drain(..over);
    }
}
