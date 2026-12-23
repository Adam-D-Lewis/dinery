//! Who may send which request. Anything not allowed here is refused.

use dine_proto::profile::{ProfileChange, Role};
use dine_proto::{PolicyChange, Request, WorkspaceId};
use iroh::PublicKey;

/// What a preview key may open, and until when (unix seconds).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Grant {
    pub workspace: WorkspaceId,
    pub port: u16,
    pub expires: u64,
    /// The signed-in person who made it: it opens nothing once they may
    /// no longer see the sandbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    /// The local user, over the Unix socket.
    Owner,
    /// A device of this fleet: full control of its agents.
    Client(PublicKey),
    /// A preview origin's key: only the ports it was granted.
    Preview(Vec<Grant>),
    /// A machine on the join ALPN that has not joined yet.
    Joining,
    /// A key on the pair ALPN, in the fleet or not: it may only ask to join
    /// or bring a one-time code (docs/pairing.md).
    Pairing(PublicKey),
    /// Another machine of this fleet: it may only exchange fleet logs.
    Machine(PublicKey),
    /// Anyone reaching the `--lan-open` WebSocket port with an allowed
    /// Origin: a device's rights, with no key behind them.
    LanOpen,
    /// A person the sign-in proxy named on the `--lan-open` port (or whom
    /// another machine's gateway vouched for), with the role the fleet's list
    /// gives them.
    User { email: String, role: Role },
}

impl Principal {
    /// Who this is, for a log line.
    pub fn describe(&self) -> String {
        match self {
            Principal::Owner => "the owner at the machine".into(),
            Principal::Client(k) => format!("device {}", &k.to_string()[..10]),
            Principal::Preview(_) => "a preview".into(),
            Principal::Joining => "a joining machine".into(),
            Principal::Pairing(k) => format!("new device {}", &k.to_string()[..10]),
            Principal::Machine(k) => format!("machine {}", &k.to_string()[..10]),
            Principal::LanOpen => "the app".into(),
            Principal::User { email, .. } => email.clone(),
        }
    }

    /// Whether `p` may see what the person `owner` (an email; `None`: the
    /// fleet owner) has: a signed-in person, whatever their role, only
    /// their own (`dine_proto::profile::owns`); the owner at the machine
    /// and the fleet's devices all. A person `users` does not list sees
    /// nothing.
    pub fn sees_owner(
        &self,
        users: &std::collections::BTreeMap<String, Role>,
        owner: Option<&str>,
    ) -> bool {
        match self {
            Principal::User { email, .. } => dine_proto::profile::owns(users, email, owner),
            _ => true,
        }
    }

    /// The signed-in person's email, for recording who started an agent.
    pub fn email(&self) -> Option<String> {
        match self {
            Principal::User { email, .. } => Some(email.clone()),
            _ => None,
        }
    }
}

/// What a role may ask, on top of the rights of a device: a viewer only
/// reads, a member changes nothing that is shared (the profile, credentials,
/// people, machines), and the owner may do all of it.
fn role_allows(role: Role, r: &Request) -> bool {
    use Request::*;
    match role {
        Role::Owner => true,
        // A member's own credentials and git identity are theirs to change;
        // the rest of the profile is shared.
        Role::Member => match r {
            // Their own agent profile, and what they share of it, too.
            ProfileUpdate { change } => matches!(
                change,
                ProfileChange::SetIdentity { .. }
                    | ProfileChange::RemoveIdentity { .. }
                    | ProfileChange::SetGithub { .. }
                    | ProfileChange::SetTerminal { .. }
                    | ProfileChange::PutFiles { .. }
                    | ProfileChange::PutBlobs { .. }
                    | ProfileChange::RemoveFile { .. }
                    | ProfileChange::Learn { .. }
                    | ProfileChange::SetPlugins { .. }
                    | ProfileChange::Share { .. }
                    | ProfileChange::Unshare { .. }
                    | ProfileChange::InShared { .. }
            ),
            Revoke { .. }
            | RenameMachine { .. }
            // What every sandbox on the machine may reach and run: shared.
            | MachineSettingsSet { .. }
            // The fleet's providers, kept with Pi's models: the same.
            | ProviderSave { .. }
            | ProviderDelete { .. }
            | ProviderModels { .. }
            // The OAuth client every connection on the machine uses.
            | ConnectorClientSet { .. }
            // The fleet's one GitHub App, and where it is installed.
            | GithubAppBegin { .. }
            | GithubInstalled { .. }
            | AwsConnectBegin { .. }
            | AwsConnectStatus { .. }
            | AzureAppSet { .. }
            | AzureAppList
            | AzureSetupBegin { .. }
            | AzureSetupStatus { .. }
            | AzureSetupCancel { .. }
            | AzureAppRemove { .. }
            | AzureConnectBegin { .. }
            | AzureConnectStatus { .. }
            | AzureConnectFinish { .. }
            | GcpConnectBegin { .. }
            | GcpConnectStatus { .. }
            | AwsTemplateSet { .. }
            // The machine's calling key and limits are shared.
            | CallLimitsSet { .. }
            | CallConnect { .. }
            | CallDisconnect
            | ConnectorClientRename { .. }
            | ConnectorClientRemove { .. }
            | SmtpSet { .. }
            | SmtpTest
            // The fleet's speech provider and its key.
            | VoiceSet { .. }
            // When and what the whole machine installs.
            | UpdateSet { .. }
            | UpdatePause { .. }
            | UpdateNow
            // Name everyone's credentials and Chrome profiles.
            | ConflictList
            | ConflictDismiss { .. } => false,
            _ => true,
        },
        // Attach is left out: a terminal accepts keystrokes.
        Role::Viewer => matches!(
            r,
            List | Watch { .. }
                | Vitals { .. }
                | Messages { .. }
                | Fleet
                | Devices
                | Me
                | VoiceGet
                | VoiceVoices
                | VoicePreview { .. }
                | VoicePrefsSet { .. }
                | Avatar
                | UserAvatar { .. }
                | Changes { .. }
                | Diff { .. }
                | ProfileGet
                | ProfileBlob { .. }
                | CredList
                | SshUseList { .. }
                | ConnectorList
                | ChromeProfileList
                | MachineSettingsGet
                | UpdateStatus
                | Presets
                | Models
                | WebConfig
                | PushKey
                | ScheduleList
                | AgentDefList
                // A person's own notifications are theirs to set and read.
                | NotifyGet
                | NotifySet { .. }
                | Inbox
                | InboxRead { .. }
                | ArtifactList
                | ArtifactGet { .. }
                | ArtifactRead { .. }
                | TranscriptList { .. }
                | TranscriptGet { .. }
                | TranscriptRead { .. }
                | CallList
                | NetAudit { .. }
                | ControlPlaneStatus
        ),
    }
}

/// The sandbox a request is about, when it is about one: a member may
/// send it only for their own, and a paused one starts again for it
/// (`crate::pause::wakes`).
pub fn named_workspace(r: &Request) -> Option<&WorkspaceId> {
    use Request::*;
    Some(match r {
        Attach { agent }
        | Screen { agent, .. }
        | StopAgent { agent }
        | SetModel { agent, .. }
        | RemoveAgent { agent }
        | SendMessage { agent, .. }
        | Interrupt { agent }
        | RenameAgent { agent, .. }
        | AgentAnswer { agent, .. }
        | Messages { agent } => &agent.workspace,
        Stop { workspace }
        | Pause { workspace }
        | Start { workspace }
        | Remove { workspace, .. }
        | ResizePlan { workspace, .. }
        | Resize { workspace, .. }
        | UpdatePolicy { workspace, .. }
        | GrantPreview { workspace, .. }
        | LanPreview { workspace, .. }
        | Changes { workspace }
        | Diff { workspace, .. }
        | Browser { workspace, .. }
        | AddProject { workspace, .. }
        | RemoveProject { workspace, .. }
        | AddAgent { workspace, .. }
        | FilePlace { workspace, .. }
        | Recover { workspace }
        | RenameGroup { workspace, .. }
        | Checkpoints { workspace }
        | FailureLog { workspace }
        | Vitals { workspace, .. }
        | SandboxAudit { workspace }
        | RestoreCheckpoint { workspace, .. }
        | FilesArchive { workspace, .. }
        | WorkPack { workspace, .. }
        | WorkPackStream { workspace, .. }
        | SetDelegate { workspace, .. }
        | ChromeProfileSave { workspace }
        | Tunnel { workspace, .. } => workspace,
        _ => return None,
    })
}

/// Whether `change` edits who may sign in: owners only.
pub fn edits_users(r: &Request) -> bool {
    matches!(
        r,
        Request::ProfileUpdate {
            change: ProfileChange::SetUser { .. } | ProfileChange::RemoveUser { .. }
        }
    )
}

fn lets_devices_in(r: &Request) -> bool {
    matches!(
        r,
        Request::PairLookup { .. }
            | Request::PairDecide { .. }
            | Request::PairInvite
            | Request::PairInviteStatus { .. }
    )
}

pub fn authorize(p: &Principal, r: &Request, now: u64) -> bool {
    use Request::*;
    if let Principal::User { role, .. } = p {
        // Letting a device in gives it a device's rights over the whole
        // fleet: a person with the owner role only, never the anonymous app.
        if lets_devices_in(r) {
            return *role == Role::Owner;
        }
        if edits_users(r) && *role != Role::Owner {
            return false;
        }
        return role_allows(*role, r) && authorize(&Principal::LanOpen, r, now);
    }
    match (p, r) {
        (Principal::Preview(grants), Tunnel { workspace, port }) => grants
            .iter()
            .any(|g| &g.workspace == workspace && g.port == *port && now < g.expires),
        (Principal::Joining, JoinFleet { .. }) => true,
        (Principal::Pairing(_), PairStart { .. } | PairPoll { .. } | PairRedeem { .. }) => true,
        (Principal::Pairing(_), _) => false,
        (_, PairStart { .. } | PairPoll { .. } | PairRedeem { .. }) => false,
        // Letting a new device in, by the code it shows: the owner at the
        // machine and a device already in. A device's approvals leave the
        // fleet with it (`crate::paired`).
        (
            Principal::Owner | Principal::Client(_),
            PairLookup { .. } | PairDecide { .. } | PairInvite | PairInviteStatus { .. },
        ) => true,
        (_, PairLookup { .. } | PairDecide { .. } | PairInvite | PairInviteStatus { .. }) => false,
        // The machine the HTTPS proxy reaches passes previews of this
        // machine's sandboxes on, with its LAN gateway's key (a device):
        // each request still needs the preview's own cookie, checked here.
        // Never a signed-in person or the LAN-open port.
        (Principal::Owner | Principal::Client(_), PreviewHttp) => true,
        (Principal::LanOpen, PreviewHttp) => false,
        // Machines fetch a newer agent profile from each other.
        (Principal::Machine(_), SyncFleet { .. } | ProfileGet | ProfileBlob { .. }) => true,
        // The machine that runs a schedule fetches its files from the one it was saved on.
        (Principal::Machine(_), FileBlob { .. }) => true,
        // A machine passes on a rename that someone it allows asked for:
        // only the machine being renamed can sign its own name.
        (Principal::Machine(_), RenameMachine { .. }) => true,
        // A sandbox's request, vouched for by the machine it runs on, which
        // knows which sandbox asked from the pipe it came up. It is answered
        // with that sandbox's rights only (`delegate`).
        (Principal::Machine(_), FromSandbox { .. }) => true,
        // The speech machine reads the fleet's voice settings, and serves
        // speech for the machines whose people talk to their agents.
        (
            Principal::Machine(_),
            VoiceGet | VoiceStream { .. } | VoiceVoices | VoicePreview { .. } | VoiceCheck,
        ) => true,
        // Another machine hands the one holding the mail password its emails.
        (Principal::Machine(_), NotifyRelay { .. }) => true,
        // A machine asks the others for their part of the network audit
        // log, for someone it let ask (`daemon::netaudit`).
        (Principal::Machine(_), NetAuditPeer { .. }) => true,
        // A worker tells the control plane which devices it served.
        (Principal::Machine(_), DevicesUsed { .. }) => true,
        // Workers and the control plane (`daemon::control`). The control
        // plane checks a passed-on request again with its asker's rights.
        (
            Principal::Machine(_),
            ToControlPlane { .. }
            | CpCredentials { .. }
            | CpApprovalAsk { .. }
            | CpApprovalGet { .. }
            | CpGithubParts { .. }
            | CpGrantImport { .. }
            | CpAwsSign { .. }
            | CpChromeProfileGet { .. }
            | CpChromeProfilePut { .. }
            // A worker keeps its workspaces' transcripts there; the control
            // plane holds each to the machine that first stored it.
            | CpTranscriptPut { .. }
            | CpTranscriptLog { .. }
            // The relay's host hands on a stack's report and says where
            // its public connect callback is.
            | CpAwsCallback { .. }
            | CpCallbackRegister { .. }
            // A worker pins the host keys it read on a sandbox's first login,
            // and records the signatures its sandboxes' logins asked for.
            | SshKeyPin { .. }
            | SshUsesRecord { .. }
            | CredsChanged { .. }
            | StateExport
            | StateBlob { .. }
            | StateDrop
            | StateRelease { .. }
            | StateVerify { .. }
            | RunStart { .. }
            | RunCheck { .. }
            | RunCleanup { .. }
            | ControlPlaneStatus,
        ) => true,
        (Principal::Preview(_) | Principal::Joining | Principal::Machine(_), _) => false,
        // Never reached: users are handled above.
        (Principal::User { .. }, _) => false,
        // Unwrapped by the stream handler before anything is decided.
        (_, AsUser { .. }) => false,
        // These arrive only from the principals above.
        (
            Principal::Owner | Principal::Client(_) | Principal::LanOpen,
            JoinFleet { .. }
            | SyncFleet { .. }
            | SshUsesRecord { .. }
            | DevicesUsed { .. }
            | NetAuditPeer { .. }
            | FromSandbox { .. }
            | FileBlob { .. }
            | NotifyRelay { .. }
            | ToControlPlane { .. }
            | CpCredentials { .. }
            | CpApprovalAsk { .. }
            | CpApprovalGet { .. }
            | CpGithubParts { .. }
            | CpGrantImport { .. }
            | CpAwsSign { .. }
            | CpChromeProfileGet { .. }
            | CpChromeProfilePut { .. }
            | CpTranscriptPut { .. }
            | CpTranscriptLog { .. }
            | CpAwsCallback { .. }
            | CpCallbackRegister { .. }
            | CredsChanged { .. }
            | StateExport
            | StateBlob { .. }
            | StateDrop
            | StateRelease { .. }
            | StateVerify { .. }
            | RunStart { .. }
            | RunCheck { .. }
            | RunCleanup { .. },
        ) => false,
        // Choosing the control plane moves the fleet's secrets: the owner
        // at the machine only.
        (Principal::Owner, ControlPlaneSet { .. } | GrantLedger) => true,
        (Principal::Client(_) | Principal::LanOpen, ControlPlaneSet { .. } | GrantLedger) => false,
        // Adding devices or machines, joining another fleet, and mounting host
        // folders give lasting access to this machine: the local owner only,
        // so a stolen phone cannot widen its reach. Stopping agents and
        // stopping or deleting sandboxes only narrow it (a device can already
        // type Ctrl-C or `rm -rf` into a terminal), so every device may.
        (Principal::Owner, Join { .. } | CreateInvite | AddClient { .. }) => true,
        (
            Principal::Client(_) | Principal::LanOpen,
            Join { .. } | CreateInvite | AddClient { .. },
        ) => false,
        // Update settings are the owner's at the machine: a device may only
        // turn updates on (`update::device_may_set`), resume them and check
        // now, which install nothing unsigned. Pausing would stop fixes
        // from installing, and outlive the device's revocation.
        (Principal::Owner | Principal::Client(_) | Principal::LanOpen, UpdateSet { .. }) => true,
        (Principal::Client(_) | Principal::LanOpen, UpdatePause { paused: true }) => false,
        // Where every machine and device of the fleet connects: a stolen
        // phone must not move the fleet onto a relay of its choosing.
        (Principal::Owner, SetRelay { .. } | RelayReach { .. }) => true,
        (Principal::Client(_) | Principal::LanOpen, SetRelay { .. } | RelayReach { .. }) => false,
        // Serving the app over plain HTTP on the network is a risk the
        // owner takes at the machine (docs/self-hosting.md).
        (Principal::Owner, LanApp { .. }) => true,
        (Principal::Client(_) | Principal::LanOpen, LanApp { .. }) => false,
        // A credential plug-in is a program that runs on the machine with
        // real secrets: installing or removing one is the owner's at the
        // machine, like mounting a host folder.
        (Principal::Owner, CredPluginInstall { .. } | CredPluginRemove { .. }) => true,
        (
            Principal::Client(_) | Principal::LanOpen,
            CredPluginInstall { .. } | CredPluginRemove { .. },
        ) => false,
        // The setup script runs as root in the image every new sandbox
        // starts from, and what it printed may say anything: the owner at
        // the machine only, so a stolen phone cannot plant a program in
        // every sandbox to come.
        (Principal::Owner, SetupScriptGet | SetupScriptSet { .. }) => true,
        (Principal::Client(_) | Principal::LanOpen, SetupScriptGet | SetupScriptSet { .. }) => {
            false
        }
        (
            Principal::Client(_) | Principal::LanOpen,
            UpdatePolicy {
                change: PolicyChange::Mount { .. },
                ..
            },
        ) => false,
        (
            Principal::Owner | Principal::Client(_) | Principal::LanOpen,
            New { .. }
            | List
            | Attach { .. }
            // Reads what a terminal shows, typing nothing into it.
            | Screen { .. }
            | Stop { .. }
            | Pause { .. }
            | Start { .. }
            | Remove { .. }
            | StopAgent { .. }
            // Restarts the agent on its own session; a grant it brings is
            // checked as `UpdatePolicy`'s.
            | SetModel { .. }
            | RemoveAgent { .. }
            // Like typing into its terminal, but kept until it is ready.
            | SendMessage { .. }
            // One Esc into its terminal, as an attached person would press.
            | Interrupt { .. }
            // A name of the owner's in the record: nothing runs or changes in the sandbox.
            | RenameAgent { .. }
            | RenameGroup { .. }
            | Messages { .. }
            | Watch { .. }
            | Fleet
            // Each device's last use only to those who see every device's
            // (`Daemon::devices`).
            | Devices
            | Revoke { .. }
            // A name grants nothing and can be changed back, like removing
            // a device: a device's right, unlike adding or removing machines.
            | RenameMachine { .. }
            // Like a credential, a setting of the machine's own sandboxes:
            // which models Pi offers there and which hosts on its network
            // they may reach on TCP 443.
            | MachineSettingsGet
            | MachineSettingsSet { .. }
            | ProviderSave { .. }
            | ProviderDelete { .. }
            | ProviderModels { .. }
            // Only proposes: it starts nothing, and uses a model the asker
            // could already start an agent with.
            | Propose { .. }
            | UpdateStatus
            | UpdatePause { .. }
            | UpdateNow
            | Tunnel { .. }
            | GrantPreview { .. }
            | LanPreview { .. }
            | ProfileGet
            | Changes { .. }
            | Diff { .. }
            | ProfileUpdate { .. }
            | NetDefaultSet { .. }
            | ProfileBlob { .. }
            | ProfileUpload { .. }
            | UpdatePolicy { .. }
            // A resize changes only what UpdatePolicy's Resources already may.
            | ResizePlan { .. }
            | Resize { .. }
            | CredAdd { .. }
            | CredList
            | GithubRepos { .. }
            | GithubFeed { .. }
            | GithubPull { .. }
            | GithubUsage
            | CredRemove { .. }
            | CredDefault { .. }
            | CredTags { .. }
            | CredRename { .. }
            | CredSetValue { .. }
            | SshKeyAdd { .. }
            | SshKeyHosts { .. }
            | KubeAdd { .. }
            | KubeLimits { .. }
            | CloudAdd { .. }
            | DbAdd { .. }
            | DbGuard { .. }
            | DbTest { .. }
            // Like a database: a credential of the asker's, checked
            // against a plug-in the owner installed.
            | CredPluginAdd { .. }
            | CredPluginList
            | SshKeyPin { .. }
            | SshKeyUnpin { .. }
            | SshUseList { .. }
            | CredCheck { .. }
            | AddProject { .. }
            | RemoveProject { .. }
            | AddAgent { .. }
            // A member's own sandboxes only (`member_scope`).
            | SetDelegate { .. }
            | Me
            | Avatar
            | UserAvatar { .. }
            | PushKey
            | PushSubscribe { .. }
            | PushUnsubscribe { .. }
            | Browser { .. }
            | Prepare
            | Presets
            | Models
            | WebConfig
            | ScheduleList
            | ScheduleSave { .. }
            | ScheduleDelete { .. }
            | SchedulePause { .. }
            | ScheduleRunNow { .. }
            // Custom agents start only what New agent and schedules could.
            | AgentDefList
            | AgentDefSave { .. }
            | AgentDefRemove { .. }
            | AgentDefStart { .. }
            | CredAddOauth { .. }
            // A Chrome profile is its maker's own (`daemon::chrome`).
            | ChromeProfileList
            | ChromeProfileImport { .. }
            | ChromeProfileSet { .. }
            | ChromeProfileRemove { .. }
            | ChromeProfileSignIn { .. }
            | ChromeProfileSave { .. }
            // A connection is a credential of the person who makes it.
            | ConnectorList
            | ConnectorClientSet { .. }
            | ConnectorClientRename { .. }
            | ConnectorClientRemove { .. }
            | ConnectBegin { .. }
            | TokenConnect { .. }
            | ConnectFinish { .. }
            | ChatgptConnectBegin { .. }
            | ChatgptConnectFinish { .. }
            | GithubAppBegin { .. }
            | GithubInstalled { .. }
            | AwsConnectBegin { .. }
            | AwsConnectStatus { .. }
            | AzureAppSet { .. }
            | AzureAppList
            | AzureSetupBegin { .. }
            | AzureSetupStatus { .. }
            | AzureSetupCancel { .. }
            | AzureAppRemove { .. }
            | AzureConnectBegin { .. }
            | AzureConnectStatus { .. }
            | AzureConnectFinish { .. }
            | GcpConnectBegin { .. }
            | GcpConnectStatus { .. }
            | AwsTemplateSet { .. }
            | ConnectionRename { .. }
            | GithubLimits { .. }
            // Dropped files go only where a terminal could already type them.
            | FileUpload { .. }
            | FilePlace { .. }
            | NotifyGet
            | NotifySet { .. }
            | SmtpSet { .. }
            | SmtpTest
            // Speech in and out for the person's own conversations; the key
            // stays on the control plane.
            | VoiceGet
            | VoiceSet { .. }
            | VoicePrefsSet { .. }
            | VoiceVoices
            | VoicePreview { .. }
            | VoiceCheck
            | VoiceStream { .. }
            | AgentAnswer { .. }
            | Inbox
            | InboxRead { .. }
            // Documents the device's agents published (members: their own).
            | ArtifactList
            | ArtifactGet { .. }
            | ArtifactRead { .. }
            | ArtifactDelete { .. }
            // Transcripts of the device's workspaces (people: their own).
            | TranscriptList { .. }
            | TranscriptGet { .. }
            | TranscriptRead { .. }
            | TranscriptDelete { .. }
            // Calls the device's agents asked for (members: their own);
            // the key and limits are the owner's (`role_allows`).
            | CallList
            | CallDecide { .. }
            // Actions the device's agents asked to do with approval
            // (members: their own).
            | ApprovalList
            | ApprovalDecide { .. }
            | CallHangUp { .. }
            | CallLimitsSet { .. }
            | CallConnect { .. }
            | CallDisconnect
            // The person's own orchestrator chat; approving a proposal is
            // the app sending its ordinary request, checked as any other.
            | ChatStart { .. }
            | ChatGet { .. }
            | ChatSend { .. }
            | ChatDecide { .. }
            | ChatOutcome { .. }
            // Bring back or read what is already the device's to start and see.
            | Recover { .. }
            | Checkpoints { .. }
            | FailureLog { .. }
            // What `List` shows of it, over the last minutes.
            | Vitals { .. }
            | SandboxAudit { .. }
            // The network audit log: a person gets their own sandboxes'.
            | NetAudit { .. }
            | NetVerify
            | RestoreCheckpoint { .. }
            | FilesArchive { .. }
            | WorkPack { .. }
            | WorkPackStream { .. }
            | FileUploadStream { .. }
            // Answered by the LAN-open gateway only; redeemed as the person
            // who asked, who must then be allowed what it does.
            | PackLink { .. }
            | DeviceLookup { .. }
            | DeviceDecide { .. }
            // What importing old state found, and dismissing it.
            | ConflictList
            | ConflictDismiss { .. }
            | ControlPlaneStatus,
        ) => true,
    }
}
