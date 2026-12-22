//! The fleet: machines and clients that trust each other, as a set of
//! signed operations. See docs/internals.md, "Fleet".
//!
//! Membership is computed from the set, so logs merge by union in any order:
//! - The genesis machine is always a member and cannot be revoked.
//! - Any machine may add a machine (an invite). A key is a member when a
//!   chain of adds by unrevoked members leads to it from the genesis
//!   machine. Revoking a key drops what only it added.
//! - Authority over the fleet is the control plane's: adding a device,
//!   revoking a key, the fleet relay and which devices are sign-in gateways
//!   count only when the current control plane signed them, or when the
//!   handover that made it control plane sealed them in. No other machine's
//!   signature on them counts, so a worker can neither make a device nor
//!   remove one.
//! - The control plane moves only by a numbered handover signed by the
//!   current control plane. Each handover seals every authority entry that
//!   counted until then, so a former control plane signs nothing that
//!   counts. Each machine keeps the handover it accepted for each number
//!   (`pins`): one signed later for a number already taken (a former
//!   control plane rewriting its past) is refused, whatever it says.
//! - A log with no handover yet (from before them) is read by the old rules
//!   until its genesis machine writes the first one (`migrate`), sealing
//!   only what it or the control plane of the old rules signed.

use iroh::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

#[derive(Debug, thiserror::Error)]
pub enum FleetError {
    #[error("the signing key is not a member of this fleet")]
    NotMember,
    #[error("that key was revoked and cannot rejoin; sign the device in again to get a new key")]
    Revoked,
    #[error("the first machine of a fleet cannot be revoked")]
    Genesis,
    #[error("that log belongs to another fleet")]
    OtherFleet,
    #[error("bad fleet file: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("{0}")]
    BadName(String),
    #[error("another machine of the fleet is already called {0}")]
    NameTaken(String),
    #[error("only the fleet's control plane may do that: run it there")]
    NotControlPlane,
    #[error(
        "that machine is the fleet's control plane: move the control plane to another machine first"
    )]
    IsControlPlane,
}

/// The longest machine name, in characters.
pub const MAX_NAME: usize = 32;

/// A machine name without the spaces around it, or why it cannot be one:
/// 1 to 32 letters, digits, spaces, dots, dashes and underscores.
pub fn check_name(name: &str) -> Result<&str, FleetError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(FleetError::BadName("a machine needs a name".into()));
    }
    if name.chars().count() > MAX_NAME {
        return Err(FleetError::BadName(format!(
            "a machine name has at most {MAX_NAME} characters"
        )));
    }
    if let Some(c) = name
        .chars()
        .find(|c| !(c.is_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_')))
    {
        return Err(FleetError::BadName(format!(
            "{c:?} cannot be in a machine name: use letters, digits, spaces, dots, dashes and underscores"
        )));
    }
    Ok(name)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OpKind {
    AddMachine { relay: String },
    AddClient,
    Revoke,
}

/// The signed part of an operation. Field order is the canonical encoding.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Op {
    pub kind: OpKind,
    pub subject: PublicKey,
    pub name: String,
    pub at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedOp {
    pub op: Op,
    pub signer: PublicKey,
    pub sig: Signature,
}

impl SignedOp {
    fn new(signer: &SecretKey, op: Op) -> SignedOp {
        let sig = signer.sign(&canonical(&op));
        SignedOp {
            op,
            signer: signer.public(),
            sig,
        }
    }

    fn verifies(&self) -> bool {
        self.signer.verify(&canonical(&self.op), &self.sig).is_ok()
    }

    fn key(&self) -> (Op, [u8; 32]) {
        (self.op.clone(), *self.signer.as_bytes())
    }

    fn id(&self) -> String {
        entry_id(&self.sig)
    }

    /// Whether only the control plane's signature makes it count.
    fn needs_authority(&self) -> bool {
        matches!(self.op.kind, OpKind::AddClient | OpKind::Revoke)
    }
}

/// How a sealed entry is named: the SHA-256 of its signature, which is
/// unique to its signer and contents.
fn entry_id(sig: &Signature) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(sig.to_bytes()))
}

fn canonical(op: &Op) -> Vec<u8> {
    let mut v = b"dine fleet op v1\n".to_vec();
    v.extend(serde_json::to_vec(op).expect("serializes"));
    v
}

/// The relay every machine and device of the fleet uses, or none for
/// the default ones. Field order is the canonical encoding.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RelaySetting {
    pub relay: Option<String>,
    pub at: u64,
}

/// A fleet relay setting signed by a machine. It lives beside the ops, not
/// among them, so an older dined that cannot read it still reads the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedRelay {
    pub setting: RelaySetting,
    pub signer: PublicKey,
    pub sig: Signature,
}

impl SignedRelay {
    fn new(signer: &SecretKey, setting: RelaySetting) -> SignedRelay {
        let sig = signer.sign(&relay_canonical(&setting));
        SignedRelay {
            setting,
            signer: signer.public(),
            sig,
        }
    }

    fn verifies(&self) -> bool {
        self.signer
            .verify(&relay_canonical(&self.setting), &self.sig)
            .is_ok()
    }
}

/// A device key the control plane marked as a sign-in gateway: a key that
/// a machine holds to pass on what the people signed in there ask. Only a
/// gateway may speak for a person (`Request::AsUser`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedGateway {
    pub key: PublicKey,
    pub signer: PublicKey,
    pub sig: Signature,
}

fn gateway_canonical(key: &PublicKey) -> Vec<u8> {
    format!("dine fleet gateway v1\n{key}").into_bytes()
}

impl SignedGateway {
    fn new(signer: &SecretKey, key: PublicKey) -> SignedGateway {
        SignedGateway {
            key,
            signer: signer.public(),
            sig: signer.sign(&gateway_canonical(&key)),
        }
    }

    fn verifies(&self) -> bool {
        self.signer
            .verify(&gateway_canonical(&self.key), &self.sig)
            .is_ok()
    }
}

/// The control plane's move to `subject`, number `seq` of the fleet's line
/// of them. `sealed` names every authority entry that counted when it was
/// made, so they go on counting under the new control plane; `excluded`
/// names what `subject` signed before while it was not the control plane,
/// which never counts. Field order is the canonical encoding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handover {
    pub seq: u64,
    pub subject: PublicKey,
    pub sealed: Vec<String>,
    #[serde(default)]
    pub excluded: Vec<String>,
    pub at: u64,
}

/// A handover signed by the control plane it moves the role from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedHandover {
    pub handover: Handover,
    pub signer: PublicKey,
    pub sig: Signature,
}

fn handover_canonical(h: &Handover) -> Vec<u8> {
    let mut v = b"dine fleet handover v1\n".to_vec();
    v.extend(serde_json::to_vec(h).expect("serializes"));
    v
}

impl SignedHandover {
    fn new(signer: &SecretKey, handover: Handover) -> SignedHandover {
        SignedHandover {
            sig: signer.sign(&handover_canonical(&handover)),
            signer: signer.public(),
            handover,
        }
    }

    /// How a machine names the handover it accepted (`Pins`).
    pub fn id(&self) -> String {
        entry_id(&self.sig)
    }

    fn verifies(&self) -> bool {
        self.signer
            .verify(&handover_canonical(&self.handover), &self.sig)
            .is_ok()
    }
}

/// A machine's claim to be the fleet's control plane, signed by it. Like
/// relay settings it lives beside the ops, so an older dined still reads
/// the log (and ignores it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedClaim {
    pub at: u64,
    pub signer: PublicKey,
    pub sig: Signature,
}

impl SignedClaim {
    fn new(signer: &SecretKey, at: u64) -> SignedClaim {
        SignedClaim {
            at,
            signer: signer.public(),
            sig: signer.sign(&claim_canonical(at)),
        }
    }

    fn verifies(&self) -> bool {
        self.signer
            .verify(&claim_canonical(self.at), &self.sig)
            .is_ok()
    }
}

fn claim_canonical(at: u64) -> Vec<u8> {
    format!("dine fleet control plane v1\n{at}").into_bytes()
}

fn relay_canonical(s: &RelaySetting) -> Vec<u8> {
    let mut v = b"dine fleet relay v1\n".to_vec();
    v.extend(serde_json::to_vec(s).expect("serializes"));
    v
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Members {
    pub machines: BTreeMap<PublicKey, (String, String)>,
    pub clients: BTreeMap<PublicKey, String>,
}

impl Members {
    /// The machines with `first` at the front, so a client knows which
    /// machine answered.
    pub fn machines_from(&self, first: &PublicKey) -> Vec<(PublicKey, (String, String))> {
        let mut v: Vec<_> = self.machines.clone().into_iter().collect();
        v.sort_by_key(|(k, _)| k != first);
        v
    }
}

/// On disk and on the wire. Ops with bad signatures are dropped on load.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "FleetFile", into = "FleetFile")]
pub struct Fleet {
    genesis: SignedOp,
    ops: Vec<SignedOp>,
    relays: Vec<SignedRelay>,
    /// Claims from before handovers: read only while the log has none.
    control_planes: Vec<SignedClaim>,
    handovers: Vec<SignedHandover>,
    gateways: Vec<SignedGateway>,
    /// The handover this machine accepted for each number, by id: kept
    /// apart from the log (`set_pins`, `pins`), never synced.
    pinned: Pins,
    /// What the entries above mean, worked out once per change.
    view: OnceLock<View>,
}

/// The handover a machine accepted for each number, by `SignedHandover::id`.
pub type Pins = BTreeMap<u64, String>;

#[derive(Serialize, Deserialize)]
struct FleetFile {
    genesis: SignedOp,
    ops: Vec<SignedOp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    relays: Vec<SignedRelay>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    control_planes: Vec<SignedClaim>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    handovers: Vec<SignedHandover>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    gateways: Vec<SignedGateway>,
}

impl TryFrom<FleetFile> for Fleet {
    type Error = String;
    fn try_from(f: FleetFile) -> Result<Fleet, String> {
        let g = &f.genesis;
        if !g.verifies()
            || g.signer != g.op.subject
            || !matches!(g.op.kind, OpKind::AddMachine { .. })
        {
            return Err("bad genesis op".into());
        }
        Ok(Fleet {
            genesis: f.genesis,
            ops: f.ops.into_iter().filter(SignedOp::verifies).collect(),
            relays: f.relays.into_iter().filter(SignedRelay::verifies).collect(),
            control_planes: f
                .control_planes
                .into_iter()
                .filter(SignedClaim::verifies)
                .collect(),
            handovers: f
                .handovers
                .into_iter()
                .filter(SignedHandover::verifies)
                .collect(),
            gateways: f
                .gateways
                .into_iter()
                .filter(SignedGateway::verifies)
                .collect(),
            pinned: Pins::new(),
            view: OnceLock::new(),
        })
    }
}

impl From<Fleet> for FleetFile {
    fn from(f: Fleet) -> FleetFile {
        FleetFile {
            genesis: f.genesis,
            ops: f.ops,
            relays: f.relays,
            control_planes: f.control_planes,
            handovers: f.handovers,
            gateways: f.gateways,
        }
    }
}

/// What a log means: who is in, who is out, and who holds authority.
#[derive(Debug, Clone, Default)]
struct View {
    machines: BTreeSet<PublicKey>,
    clients: BTreeSet<PublicKey>,
    revoked: BTreeSet<PublicKey>,
    control_plane: Option<PublicKey>,
    /// How many handovers led to it; 0 in a log read by the old rules.
    seq: u64,
    /// The authority entries that count, by `entry_id`: what the next
    /// handover seals.
    counted: BTreeSet<String>,
    gateways: BTreeSet<PublicKey>,
    /// Whether the log has handovers, and so authority rules.
    ruled: bool,
    /// The handovers followed, by number.
    chosen: Pins,
}

impl Fleet {
    pub fn genesis(machine: &SecretKey, name: &str, relay: &str, at: u64) -> Fleet {
        let op = Op {
            kind: OpKind::AddMachine {
                relay: relay.into(),
            },
            subject: machine.public(),
            name: name.into(),
            at,
        };
        Fleet {
            genesis: SignedOp::new(machine, op),
            ops: Vec::new(),
            relays: Vec::new(),
            control_planes: Vec::new(),
            handovers: Vec::new(),
            gateways: Vec::new(),
            pinned: Pins::new(),
            view: OnceLock::new(),
        }
    }

    pub fn from_json(s: &str) -> Result<Fleet, FleetError> {
        Ok(serde_json::from_str(s)?)
    }

    pub fn genesis_key(&self) -> PublicKey {
        self.genesis.signer
    }

    /// Forgets what the log meant: called on every change.
    fn changed(&mut self) {
        self.view = OnceLock::new();
    }

    fn view(&self) -> &View {
        self.view.get_or_init(|| self.work_out())
    }

    /// The handovers this machine accepted before, so a different one for
    /// the same number never counts here.
    pub fn set_pins(&mut self, pins: Pins) {
        self.pinned = pins;
        self.changed();
    }

    /// The handovers followed now, by number: what to keep as pins.
    pub fn pins(&self) -> Pins {
        let mut p = self.pinned.clone();
        p.extend(self.view().chosen.clone());
        p
    }

    /// Handover numbers for which the machine that signed the one followed
    /// signed another too: a former control plane rewriting its past. The
    /// pins ignore them; this is for the log.
    pub fn equivocations(&self) -> Vec<u64> {
        let mut seen: BTreeMap<(u64, PublicKey), usize> = BTreeMap::new();
        for h in &self.handovers {
            *seen.entry((h.handover.seq, h.signer)).or_default() += 1;
        }
        seen.into_iter()
            .filter(|(_, n)| *n > 1)
            .map(|((seq, _), _)| seq)
            .collect()
    }

    pub fn add_client(
        &mut self,
        signer: &SecretKey,
        client: PublicKey,
        name: &str,
        at: u64,
    ) -> Result<(), FleetError> {
        self.append(
            signer,
            Op {
                kind: OpKind::AddClient,
                subject: client,
                name: name.into(),
                at,
            },
        )
    }

    pub fn add_machine(
        &mut self,
        signer: &SecretKey,
        machine: PublicKey,
        name: &str,
        relay: &str,
        at: u64,
    ) -> Result<(), FleetError> {
        self.append(
            signer,
            Op {
                kind: OpKind::AddMachine {
                    relay: relay.into(),
                },
                subject: machine,
                name: name.into(),
                at,
            },
        )
    }

    /// Revokes `subject`, signed by the control plane. The genesis machine
    /// and the control plane itself cannot be revoked.
    pub fn revoke(
        &mut self,
        signer: &SecretKey,
        subject: PublicKey,
        at: u64,
    ) -> Result<(), FleetError> {
        if subject == self.genesis_key() {
            return Err(FleetError::Genesis);
        }
        if self.control_plane() == Some(subject) {
            return Err(FleetError::IsControlPlane);
        }
        self.append(
            signer,
            Op {
                kind: OpKind::Revoke,
                subject,
                name: String::new(),
                at,
            },
        )
    }

    /// The signing machine's new name. It is the add the machine signs for
    /// itself to move its relay, with its current relay, so every version
    /// of dine reads it. Names are unique in the fleet, ignoring case.
    pub fn rename(&mut self, me: &SecretKey, name: &str, at: u64) -> Result<String, FleetError> {
        let name = check_name(name)?.to_owned();
        let members = self.members();
        let Some((_, relay)) = members.machines.get(&me.public()) else {
            return Err(FleetError::NotMember);
        };
        if let Some((_, (taken, _))) = members
            .machines
            .iter()
            .find(|(k, (n, _))| **k != me.public() && n.to_lowercase() == name.to_lowercase())
        {
            return Err(FleetError::NameTaken(taken.clone()));
        }
        let relay = relay.clone();
        self.self_add(me, &name, &relay, at)?;
        Ok(name)
    }

    /// Records the signing machine's new relay under its current name.
    pub fn move_relay(&mut self, me: &SecretKey, relay: &str, at: u64) -> Result<(), FleetError> {
        let name = match self.members().machines.get(&me.public()) {
            Some((name, _)) => name.clone(),
            None => return Err(FleetError::NotMember),
        };
        self.self_add(me, &name, relay, at)
    }

    /// The add a machine signs for itself, dated after its own last one so
    /// it wins even within the same second.
    fn self_add(
        &mut self,
        me: &SecretKey,
        name: &str,
        relay: &str,
        at: u64,
    ) -> Result<(), FleetError> {
        let last = self
            .ops
            .iter()
            .chain([&self.genesis])
            .filter(|o| o.signer == me.public() && o.op.subject == me.public())
            .map(|o| o.op.at)
            .max()
            .unwrap_or(0);
        self.add_machine(me, me.public(), name, relay, at.max(last.saturating_add(1)))
    }

    /// The fleet's control plane: the subject of the latest handover, the
    /// genesis machine before any. A log from before handovers is read as
    /// before them: the latest claim by a current machine.
    pub fn control_plane(&self) -> Option<PublicKey> {
        self.view().control_plane
    }

    /// Whether the log has handovers, and so authority rules.
    pub fn is_ruled(&self) -> bool {
        self.view().ruled
    }

    /// How many handovers the control plane went through.
    pub fn handovers(&self) -> u64 {
        self.view().seq
    }

    /// Whether the log holds handovers, followed or not.
    pub fn has_handovers(&self) -> bool {
        !self.handovers.is_empty()
    }

    fn require_control_plane(&self, me: &SecretKey) -> Result<(), FleetError> {
        if !self.is_machine(&me.public()) {
            return Err(FleetError::NotMember);
        }
        if self.control_plane() != Some(me.public()) {
            return Err(FleetError::NotControlPlane);
        }
        Ok(())
    }

    /// Every authority entry of the log, by id, with its signer.
    fn authority_entries(&self) -> Vec<(String, PublicKey)> {
        let ops = self
            .ops
            .iter()
            .filter(|o| o.needs_authority())
            .map(|o| (o.id(), o.signer));
        let relays = self.relays.iter().map(|r| (entry_id(&r.sig), r.signer));
        let gateways = self.gateways.iter().map(|g| (entry_id(&g.sig), g.signer));
        ops.chain(relays).chain(gateways).collect()
    }

    /// The next handover from what counts now.
    fn next_handover(&self, subject: PublicKey, at: u64) -> Handover {
        let v = self.view();
        let excluded = self
            .authority_entries()
            .into_iter()
            .filter(|(id, signer)| *signer == subject && !v.counted.contains(id))
            .map(|(id, _)| id)
            .collect();
        Handover {
            seq: v.seq + 1,
            subject,
            sealed: v.counted.iter().cloned().collect(),
            excluded,
            at,
        }
    }

    /// The control plane (`me`) hands its role to the machine `to`.
    pub fn hand_over(&mut self, me: &SecretKey, to: PublicKey, at: u64) -> Result<(), FleetError> {
        self.require_control_plane(me)?;
        if !self.is_machine(&to) {
            return Err(FleetError::NotMember);
        }
        if to == me.public() {
            return Ok(());
        }
        let h = self.next_handover(to, at);
        self.handovers.push(SignedHandover::new(me, h));
        self.changed();
        Ok(())
    }

    /// On the genesis machine, once: the first handover, from which the
    /// log follows authority rules. It goes to this machine when it runs
    /// as the control plane (`holds_state`), else to the control plane the
    /// old rules name. It seals the revokes the old rules counted, and the
    /// devices and relay settings this machine or that control plane
    /// signed: a device another machine let in under the old rules must be
    /// let in again, and no device becomes a sign-in gateway by its name.
    /// Returns whether it changed.
    pub fn migrate(
        &mut self,
        me: &SecretKey,
        holds_state: bool,
        at: u64,
    ) -> Result<bool, FleetError> {
        if me.public() != self.genesis_key() {
            return Err(FleetError::NotControlPlane);
        }
        // An older dine saving the log drops the handovers it does not
        // know; this machine's pin on its lost first handover would then
        // block every first handover after it, and the log would be read
        // by the old rules for good. Only this machine's key signs a first
        // handover, so that pin guards nothing: it goes.
        let lost = self
            .pinned
            .get(&1)
            .is_some_and(|id| !self.handovers.iter().any(|h| h.id() == *id));
        if lost {
            self.pinned.remove(&1);
            self.changed();
        }
        if self.is_ruled() {
            return Ok(lost);
        }
        let old = self.legacy_view();
        let subject = match holds_state {
            true => me.public(),
            false => old.control_plane.unwrap_or(me.public()),
        };
        let trusted = |k: &PublicKey| *k == me.public() || *k == subject;
        let sealed: BTreeSet<String> = self
            .ops
            .iter()
            .filter(|o| old.counted.contains(&o.id()))
            .filter(|o| o.op.kind == OpKind::Revoke || trusted(&o.signer))
            .map(SignedOp::id)
            .chain(
                self.relays
                    .iter()
                    .filter(|r| trusted(&r.signer) && old.counted.contains(&entry_id(&r.sig)))
                    .map(|r| entry_id(&r.sig)),
            )
            .collect();
        let h = Handover {
            seq: 1,
            subject,
            sealed: sealed.into_iter().collect(),
            excluded: Vec::new(),
            at,
        };
        self.handovers.push(SignedHandover::new(me, h));
        self.changed();
        Ok(true)
    }

    /// A control-plane claim as dine wrote them before handovers: for
    /// tests of logs from then, and of what such a claim still does.
    #[doc(hidden)]
    pub fn claim_as_before(&mut self, me: &SecretKey, at: u64) {
        self.control_planes.push(SignedClaim::new(me, at));
        self.changed();
    }

    /// `op`, signed by `signer`, added with no check of who may sign it:
    /// what an older dine, or a machine running a changed one, puts in a
    /// log. For tests of what such entries do.
    #[doc(hidden)]
    pub fn append_unchecked(&mut self, signer: &SecretKey, op: Op) {
        self.ops.push(SignedOp::new(signer, op));
        self.changed();
    }

    /// A fleet relay setting signed by `signer`, unchecked (see
    /// `append_unchecked`).
    #[doc(hidden)]
    pub fn relay_unchecked(&mut self, signer: &SecretKey, setting: RelaySetting) {
        self.relays.push(SignedRelay::new(signer, setting));
        self.changed();
    }

    /// A handover signed by `signer`, unchecked (see `append_unchecked`).
    #[doc(hidden)]
    pub fn handover_unchecked(&mut self, signer: &SecretKey, h: Handover) {
        self.handovers.push(SignedHandover::new(signer, h));
        self.changed();
    }

    /// Marks the device `key` as a sign-in gateway (`me`: the control plane).
    pub fn mark_gateway(&mut self, me: &SecretKey, key: PublicKey) -> Result<(), FleetError> {
        self.require_control_plane(me)?;
        if !self.is_client(&key) {
            return Err(FleetError::NotMember);
        }
        if self.is_gateway(&key) {
            return Ok(());
        }
        self.gateways.push(SignedGateway::new(me, key));
        self.changed();
        Ok(())
    }

    /// Whether `k` is a device that may speak for the people signed in
    /// through it. A log from before handovers marks none, and lets every
    /// device, as before.
    pub fn is_gateway(&self, k: &PublicKey) -> bool {
        let v = self.view();
        match v.ruled {
            true => v.gateways.contains(k),
            false => v.clients.contains(k),
        }
    }

    /// Adds, revokes and relay settings are the control plane's; any
    /// machine may add a machine (an invite).
    fn append(&mut self, signer: &SecretKey, op: Op) -> Result<(), FleetError> {
        let v = self.view();
        if !v.machines.contains(&signer.public()) {
            return Err(FleetError::NotMember);
        }
        if op.kind != OpKind::Revoke && v.revoked.contains(&op.subject) {
            return Err(FleetError::Revoked);
        }
        let op = SignedOp::new(signer, op);
        if op.needs_authority() && v.control_plane != Some(signer.public()) {
            return Err(FleetError::NotControlPlane);
        }
        self.ops.push(op);
        self.changed();
        Ok(())
    }

    /// Union of both logs. Both must start from the same genesis machine.
    pub fn merge(&mut self, other: &Fleet) -> Result<(), FleetError> {
        if other.genesis != self.genesis {
            return Err(FleetError::OtherFleet);
        }
        let have: BTreeSet<_> = self.ops.iter().map(SignedOp::key).collect();
        let new: Vec<SignedOp> = other
            .ops
            .iter()
            .filter(|o| !have.contains(&o.key()))
            .cloned()
            .collect();
        self.ops.extend(new);
        fn union<T: Clone + PartialEq>(mine: &mut Vec<T>, theirs: &[T]) {
            for t in theirs {
                if !mine.contains(t) {
                    mine.push(t.clone());
                }
            }
        }
        union(&mut self.relays, &other.relays);
        union(&mut self.control_planes, &other.control_planes);
        union(&mut self.handovers, &other.handovers);
        union(&mut self.gateways, &other.gateways);
        self.changed();
        Ok(())
    }

    /// Points the whole fleet at `relay`, or back at the default relays
    /// with `None`, signed by the control plane. Dated after every earlier
    /// setting, so it wins.
    pub fn set_relay(
        &mut self,
        me: &SecretKey,
        relay: Option<&str>,
        at: u64,
    ) -> Result<(), FleetError> {
        self.require_control_plane(me)?;
        let last = self.relays.iter().map(|r| r.setting.at).max();
        let at = last.map_or(at, |l| at.max(l.saturating_add(1)));
        let setting = RelaySetting {
            relay: relay.map(str::to_owned),
            at,
        };
        self.relays.push(SignedRelay::new(me, setting));
        self.changed();
        Ok(())
    }

    /// The fleet relay: the latest setting that counts, signed by a current
    /// machine.
    pub fn relay(&self) -> Option<String> {
        let v = self.view();
        self.relays
            .iter()
            .filter(|r| v.machines.contains(&r.signer) && v.counted.contains(&entry_id(&r.sig)))
            .max_by_key(|r| (r.setting.at, r.setting.relay.clone(), *r.signer.as_bytes()))
            .and_then(|r| r.setting.relay.clone())
    }

    /// The members, and the authority entries that count, when the control
    /// plane is `cp` and `sealed` names what its handover sealed.
    fn epoch(
        &self,
        cp: PublicKey,
        sealed: &BTreeSet<String>,
        excluded: &BTreeSet<String>,
        seq: u64,
    ) -> View {
        let genesis = self.genesis_key();
        let counts = |sig: &Signature, signer: &PublicKey| {
            let id = entry_id(sig);
            (*signer == cp && !excluded.contains(&id)) || sealed.contains(&id)
        };
        let revoked: BTreeSet<PublicKey> = self
            .ops
            .iter()
            .filter(|o| {
                o.op.kind == OpKind::Revoke && o.op.subject != genesis && counts(&o.sig, &o.signer)
            })
            .map(|o| o.op.subject)
            .collect();
        let adds: Vec<&SignedOp> = self
            .ops
            .iter()
            .filter(|o| match o.op.kind {
                OpKind::AddMachine { .. } => true,
                OpKind::AddClient => counts(&o.sig, &o.signer),
                OpKind::Revoke => false,
            })
            .collect();
        let (machines, clients) = closure(genesis, &adds, &revoked);
        let mut counted: BTreeSet<String> = self
            .ops
            .iter()
            .filter(|o| o.needs_authority() && counts(&o.sig, &o.signer))
            .map(SignedOp::id)
            .collect();
        counted.extend(
            self.relays
                .iter()
                .filter(|r| counts(&r.sig, &r.signer))
                .map(|r| entry_id(&r.sig)),
        );
        let gateways: Vec<&SignedGateway> = self
            .gateways
            .iter()
            .filter(|g| counts(&g.sig, &g.signer))
            .collect();
        counted.extend(gateways.iter().map(|g| entry_id(&g.sig)));
        let gateways = gateways
            .iter()
            .map(|g| g.key)
            .filter(|k| clients.contains(k))
            .collect();
        View {
            machines,
            clients,
            revoked,
            control_plane: Some(cp),
            seq,
            counted,
            gateways,
            ruled: true,
            chosen: Pins::new(),
        }
    }

    /// Follows the handovers from the genesis machine, one number at a
    /// time. At each number the candidates are those the control plane of
    /// the moment signed. When this machine accepted one for that number
    /// before (`pins`), only that one counts, so a former control plane
    /// that signs another one later (with its key stolen, say) changes
    /// nothing here; else the highest key and signature win, so every
    /// machine seeing both picks the same.
    fn work_out(&self) -> View {
        let none = BTreeSet::new();
        let mut view = self.epoch(self.genesis_key(), &none, &none, 0);
        let mut chosen = Pins::new();
        loop {
            let next = view.seq + 1;
            let pinned = self.pinned.get(&next);
            let best = self
                .handovers
                .iter()
                .filter(|h| {
                    h.handover.seq == next
                        && Some(h.signer) == view.control_plane
                        && view.machines.contains(&h.handover.subject)
                        && !view.revoked.contains(&h.handover.subject)
                        && pinned.is_none_or(|id| *id == h.id())
                })
                .max_by_key(|h| (*h.handover.subject.as_bytes(), h.sig.to_bytes()));
            let Some(h) = best else { break };
            chosen.insert(next, h.id());
            let sealed = h.handover.sealed.iter().cloned().collect();
            let excluded = h.handover.excluded.iter().cloned().collect();
            view = self.epoch(h.handover.subject, &sealed, &excluded, next);
        }
        view.chosen = chosen;
        match view.seq {
            0 => self.legacy_view(),
            _ => view,
        }
    }

    /// The log by the rules from before handovers: any machine's adds and
    /// revokes count, and the latest claim names the control plane.
    fn legacy_view(&self) -> View {
        let adds = self.adds();
        let genesis = self.genesis_key();
        let (ever_machines, _) = closure(genesis, &adds, &BTreeSet::new());
        let revokes: Vec<&SignedOp> = self
            .ops
            .iter()
            .filter(|o| {
                o.op.kind == OpKind::Revoke
                    && ever_machines.contains(&o.signer)
                    && o.op.subject != genesis
            })
            .collect();
        let revoked: BTreeSet<PublicKey> = revokes.iter().map(|o| o.op.subject).collect();
        let (machines, clients) = closure(genesis, &adds, &revoked);
        let mut counted: BTreeSet<String> = revokes.iter().map(|o| o.id()).collect();
        counted.extend(
            self.ops
                .iter()
                .filter(|o| {
                    o.op.kind == OpKind::AddClient
                        && machines.contains(&o.signer)
                        && clients.contains(&o.op.subject)
                })
                .map(SignedOp::id),
        );
        counted.extend(
            self.relays
                .iter()
                .filter(|r| machines.contains(&r.signer))
                .map(|r| entry_id(&r.sig)),
        );
        let claimed = self
            .control_planes
            .iter()
            .filter(|c| machines.contains(&c.signer))
            .max_by_key(|c| (c.at, *c.signer.as_bytes()))
            .map(|c| c.signer);
        let control_plane = claimed.or(Some(genesis).filter(|g| machines.contains(g)));
        View {
            machines,
            clients,
            revoked,
            control_plane,
            seq: 0,
            counted,
            gateways: BTreeSet::new(),
            ruled: false,
            chosen: Pins::new(),
        }
    }

    fn adds(&self) -> Vec<&SignedOp> {
        self.ops
            .iter()
            .filter(|o| o.op.kind != OpKind::Revoke)
            .collect()
    }

    /// The adds that count now.
    fn counted_adds(&self) -> Vec<&SignedOp> {
        let v = self.view();
        self.ops
            .iter()
            .filter(|o| match o.op.kind {
                OpKind::AddMachine { .. } => true,
                OpKind::AddClient => v.counted.contains(&o.id()),
                OpKind::Revoke => false,
            })
            .collect()
    }

    pub fn members(&self) -> Members {
        let v = self.view();
        let mut m = Members::default();
        let mut adds: Vec<&SignedOp> = self
            .counted_adds()
            .into_iter()
            .filter(|o| v.machines.contains(&o.signer))
            .collect();
        adds.sort_by(|a, b| (a.op.at, &a.op).cmp(&(b.op.at, &b.op)));
        let OpKind::AddMachine { relay } = &self.genesis.op.kind else {
            unreachable!("checked on load")
        };
        m.machines.insert(
            self.genesis_key(),
            (self.genesis.op.name.clone(), relay.clone()),
        );
        for o in &adds {
            match &o.op.kind {
                // The first add names a machine; after that only the machine
                // itself may move its relay, so no other member can pin it
                // somewhere wrong.
                OpKind::AddMachine { relay } if v.machines.contains(&o.op.subject) => {
                    let known = m.machines.contains_key(&o.op.subject);
                    if !known || o.signer == o.op.subject {
                        m.machines
                            .insert(o.op.subject, (o.op.name.clone(), relay.clone()));
                    }
                }
                // The earliest add of a client names it.
                OpKind::AddClient if v.clients.contains(&o.op.subject) => {
                    m.clients.entry(o.op.subject).or_insert(o.op.name.clone());
                }
                _ => {}
            }
        }
        m
    }

    pub fn is_client(&self, k: &PublicKey) -> bool {
        self.view().clients.contains(k)
    }

    pub fn is_machine(&self, k: &PublicKey) -> bool {
        self.view().machines.contains(k)
    }

    /// A current machine or device (a LAN gateway is a device). Revoked
    /// keys never are.
    pub fn is_member(&self, k: &PublicKey) -> bool {
        let v = self.view();
        v.machines.contains(k) || v.clients.contains(k)
    }

    /// Revoked keys stay revoked and can never be added again.
    pub fn is_revoked(&self, k: &PublicKey) -> bool {
        self.view().revoked.contains(k)
    }

    /// Who loses access if `subject` is revoked: the key itself and every
    /// member that only it vouched for.
    pub fn would_drop(&self, subject: &PublicKey) -> Vec<PublicKey> {
        let v = self.view();
        let mut revoked = v.revoked.clone();
        revoked.insert(*subject);
        let (m2, c2) = closure(self.genesis_key(), &self.counted_adds(), &revoked);
        let before: BTreeSet<PublicKey> = v.machines.union(&v.clients).copied().collect();
        let after: BTreeSet<PublicKey> = m2.union(&c2).copied().collect();
        let mut dropped: Vec<PublicKey> = before.difference(&after).copied().collect();
        dropped.sort_by_key(|k| (k != subject, self.first_added(k)));
        dropped
    }

    fn first_added(&self, k: &PublicKey) -> u64 {
        self.ops
            .iter()
            .filter(|o| &o.op.subject == k)
            .map(|o| o.op.at)
            .min()
            .unwrap_or(0)
    }
}

/// (machines, clients) reachable from `root` through adds signed by
/// unrevoked machines.
type Keys = (BTreeSet<PublicKey>, BTreeSet<PublicKey>);

fn closure(root: PublicKey, adds: &[&SignedOp], revoked: &BTreeSet<PublicKey>) -> Keys {
    let mut machines = BTreeSet::from([root]);
    let mut clients = BTreeSet::new();
    loop {
        let before = machines.len() + clients.len();
        for o in adds {
            if !machines.contains(&o.signer)
                || revoked.contains(&o.signer)
                || revoked.contains(&o.op.subject)
            {
                continue;
            }
            match o.op.kind {
                OpKind::AddMachine { .. } => machines.insert(o.op.subject),
                OpKind::AddClient => clients.insert(o.op.subject),
                OpKind::Revoke => false,
            };
        }
        if machines.len() + clients.len() == before {
            return (machines, clients);
        }
    }
}
