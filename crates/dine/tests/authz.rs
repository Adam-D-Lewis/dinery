use dine::authz::{Grant, Principal, authorize};
use dine_proto::{AgentSpec, Harness, Request};
use iroh::SecretKey;

fn every_request() -> Vec<Request> {
    let ws = "abcd1234".parse().unwrap();
    vec![
        Request::New {
            bare: None,
            projects: vec![],
            agent: AgentSpec {
                harness: Harness::Claude,
                prompt: None,
            },
            credentials: None,
            files: vec![],
            network: None,
            delegate: 0,
            browser_profiles: vec![],
            tune: Default::default(),
        },
        Request::List,
        // Names of the owner's in the record: edits, so never a viewer's.
        Request::RenameAgent {
            agent: "abcd1234".parse().unwrap(),
            name: Some("Billing fixes".into()),
        },
        Request::RenameGroup {
            workspace: "abcd1234".parse().unwrap(),
            name: None,
        },
        // The orchestrator chat: a person's own, so a member's too, never a viewer's.
        Request::ChatStart {
            harness: Harness::Claude,
            credential: None,
        },
        Request::ChatGet {
            after: 0,
            wait_ms: None,
        },
        Request::ChatSend {
            text: "status?".into(),
        },
        Request::ChatDecide {
            id: 1,
            approve: true,
        },
        Request::ChatOutcome {
            id: 1,
            ok: true,
            text: "deleted".into(),
        },
        Request::Attach {
            agent: "abcd1234".parse().unwrap(),
        },
        Request::Screen {
            agent: "abcd1234".parse().unwrap(),
            lines: 40,
        },
        Request::Stop {
            workspace: "abcd1234".parse().unwrap(),
        },
        Request::Start {
            workspace: "abcd1234".parse().unwrap(),
        },
        Request::Remove {
            workspace: ws,
            force: false,
        },
        Request::StopAgent {
            agent: "abcd1234.1".parse().unwrap(),
        },
        Request::RemoveAgent {
            agent: "abcd1234.1".parse().unwrap(),
        },
        Request::Watch { usage: false },
        Request::UpdatePolicy {
            workspace: "abcd1234".parse().unwrap(),
            change: dine_proto::PolicyChange::NetReset,
        },
        Request::ResizePlan {
            workspace: "abcd1234".parse().unwrap(),
            resize: dine_proto::Resize::default(),
        },
        Request::Resize {
            workspace: "abcd1234".parse().unwrap(),
            resize: dine_proto::Resize::default(),
        },
        Request::ConnectorList,
        Request::ChromeProfileList,
        Request::ChromeProfileImport {
            name: "Work".into(),
            archive: String::new(),
        },
        Request::ChromeProfileSet {
            profile: "Work".into(),
            rename: None,
            read_only: Some(true),
        },
        Request::ChromeProfileRemove {
            profile: "Work".into(),
        },
        Request::ConnectorClientSet {
            provider: "google".into(),
            client: None,
            label: None,
            client_id: "c".into(),
            client_secret: None,
            redirect_uri: "https://dine.example.com/connectors/callback".into(),
        },
        Request::ConnectorClientRename {
            provider: "google".into(),
            client: "default".into(),
            label: "Work".into(),
        },
        Request::ConnectorClientRemove {
            provider: "google".into(),
            client: None,
        },
        Request::ConnectBegin {
            provider: "google".into(),
            client: None,
            scopes: vec!["gmail.readonly".into()],
            redirect_uri: "https://dine.example.com/connectors/callback".into(),
            reconnect: None,
            account: None,
        },
        Request::ConnectionRename {
            credential: "google-1".into(),
            label: Some("Work mail".into()),
        },
        Request::ConnectFinish {
            state: "s".into(),
            code: Some("c".into()),
            error: None,
        },
        Request::CredAdd {
            name: "n".into(),
            env: "E".into(),
            hosts: vec![],
            value: Some("v".into()),
            headers: vec![],
        },
        Request::CredList,
        Request::GithubRepos {
            credential: None,
            refresh: false,
            name: None,
        },
        Request::CreateInvite,
        Request::RelayReach {
            host: "relay.example.com".into(),
        },
        Request::SetRelay {
            relay: Some("https://relay.example.com".into()),
        },
        Request::PushKey,
        Request::Prepare,
        Request::Browser {
            workspace: "abcd1234".parse().unwrap(),
            on: true,
        },
        Request::PushSubscribe {
            endpoint: "e".into(),
            p256dh: "k".into(),
            auth: "a".into(),
        },
        Request::PushUnsubscribe {
            endpoint: "e".into(),
        },
        Request::Join { token: "t".into() },
        Request::JoinFleet {
            code: "c".into(),
            name: "n".into(),
            relay: "r".into(),
        },
        Request::SyncFleet {
            fleet: "{}".into(),
            profile_head: None,
            schedules: None,
            updates: None,
        },
        Request::UpdateStatus,
        Request::UpdateSet {
            settings: Default::default(),
        },
        Request::UpdatePause { paused: true },
        Request::UpdateNow,
        Request::ProfileGet,
        Request::ProfileBlob {
            sha256: "a".repeat(64),
            offset: 0,
        },
        Request::ProfileUpload {
            sha256: "a".repeat(64),
            size: 1,
            offset: 0,
            data: "eA==".into(),
        },
        Request::Changes {
            workspace: "abcd1234".parse().unwrap(),
        },
        Request::Diff {
            workspace: "abcd1234".parse().unwrap(),
            project: "p".into(),
            path: "README.md".into(),
        },
        Request::ProfileUpdate {
            change: dine_proto::profile::ProfileChange::Git {
                name: "alice".into(),
                email: "alice@example.com".into(),
            },
        },
        Request::AddProject {
            workspace: "abcd1234".parse().unwrap(),
            source: dine_proto::ProjectSource::Empty { name: "x".into() },
        },
        Request::RemoveProject {
            workspace: "abcd1234".parse().unwrap(),
            name: "x".into(),
        },
        Request::AddAgent {
            workspace: "abcd1234".parse().unwrap(),
            agent: AgentSpec {
                harness: Harness::Claude,
                prompt: None,
            },
        },
        Request::CredRemove { name: "n".into() },
        Request::CredSetValue {
            name: "n".into(),
            value: dine_proto::control::Secret("v".into()),
        },
        Request::CredDefault {
            name: "n".into(),
            on: true,
        },
        Request::Fleet,
        Request::Revoke { id: "z".into() },
        Request::Tunnel {
            workspace: "abcd1234".parse().unwrap(),
            port: 8000,
        },
        Request::GrantPreview {
            workspace: "abcd1234".parse().unwrap(),
            port: 8000,
            key: "k".into(),
            ttl_secs: None,
        },
        Request::LanPreview {
            workspace: "abcd1234".parse().unwrap(),
            port: 8000,
        },
        Request::AddClient {
            key: "k".into(),
            name: "laptop".into(),
            gateway: false,
        },
        Request::WebConfig,
        Request::Presets,
        Request::ScheduleList,
        Request::ScheduleSave {
            schedule: Box::new(dine_proto::schedule::Schedule {
                id: "s1".into(),
                name: "n".into(),
                machine: "m".into(),
                target: dine_proto::schedule::Target {
                    repos: vec![],
                    harness: dine_proto::Harness::Claude,
                    prompt: "p".into(),
                    credentials: None,
                    machine: None,
                    size: None,
                    keep: dine_proto::schedule::Keep::Delete,
                    network: None,
                    agent_def: None,
                    delegate: 0,
                    browser_profiles: vec![],
                    bare: None,
                    github: None,
                },
                when: dine_proto::schedule::When::At { at: 1 },
                tz: "UTC".into(),
                paused: false,
                idle_wait_secs: 600,
                created_ms: 0,
                updated_ms: 0,
                deleted: false,
                owner: None,
                overlap: false,
                files: vec![],
                shared: Vec::new(),
                lend_credentials: false,
                auto_nudge: false,
            }),
        },
        Request::ScheduleDelete { id: "s1".into() },
        Request::SchedulePause {
            id: "s1".into(),
            paused: true,
        },
        Request::ScheduleRunNow { id: "s1".into() },
        Request::RenameMachine {
            machine: "machine-a".into(),
            name: "machine-b".into(),
        },
        Request::MachineSettingsGet,
        Request::Propose {
            text: "start an agent to triage my inbox".into(),
            catalog: Default::default(),
            stream: false,
        },
        Request::MachineSettingsSet {
            settings: dine_proto::MachineSettings {
                lan_hosts: vec!["llm.lan.example.com".into()],
                ..Default::default()
            },
        },
        Request::SetDelegate {
            workspace: "abcd1234".parse().unwrap(),
            delegate: 1,
        },
        from_sandbox(),
        Request::FileUpload {
            sha256: "0".repeat(64),
            size: 1,
            offset: 0,
            data: "eA==".into(),
        },
        Request::FilePlace {
            workspace: "abcd1234".parse().unwrap(),
            files: vec![],
        },
        Request::FileBlob {
            sha256: "0".repeat(64),
            offset: 0,
        },
        Request::NotifyGet,
        Request::NotifySet {
            prefs: Default::default(),
        },
        Request::NetDefaultSet { network: None },
        smtp_set(),
        Request::SmtpTest,
        Request::Inbox,
        Request::InboxRead { ids: vec![] },
        relay(),
        Request::AgentDefList,
        Request::AgentDefSave {
            def: Box::new(dine_proto::agents::inbox_triage()),
        },
        Request::AgentDefRemove { id: "a".into() },
        Request::ArtifactList,
        Request::ArtifactGet { id: "a".into() },
        Request::ArtifactRead {
            id: "a".into(),
            path: None,
            images: false,
            offset: 0,
            version: None,
        },
        Request::ArtifactDelete { id: "a".into() },
        Request::AgentDefStart {
            id: "a".into(),
            prompt: None,
            files: vec![],
        },
        Request::CredPluginInstall {
            dir: "/srv/plugins/redis".into(),
            name: None,
            port: None,
            upstreams: None,
            exec: None,
        },
        Request::CredPluginRemove {
            name: "redis".into(),
        },
        Request::SetupScriptGet,
        Request::SetupScriptSet {
            script: Some("apt-get install -y sqlite3\n".into()),
        },
        Request::SetupScriptSet { script: None },
        Request::CredPluginList,
        Request::CredPluginAdd {
            name: "cache".into(),
            plugin: "redis".into(),
            fields: Default::default(),
            secrets: Default::default(),
            tags: vec![],
        },
        Request::CredAddOauth {
            name: "google".into(),
            env: "GOOGLE_WORKSPACE_CLI_TOKEN".into(),
            hosts: vec!["gmail.googleapis.com".into()],
            client_id: "c".into(),
            client_secret: "s".into(),
            refresh_token: "r".into(),
            token_url: "https://oauth2.example/token".into(),
        },
    ]
}

fn smtp_set() -> Request {
    Request::SmtpSet {
        smtp: None,
        password: None,
    }
}

fn relay() -> Request {
    Request::NotifyRelay { mails: vec![] }
}

fn from_sandbox() -> Request {
    Request::FromSandbox {
        caller: dine_proto::delegate::Caller {
            machine: "m".into(),
            workspace: "abcd1234".parse().unwrap(),
            depth: 0,
            owner: None,
            delegate: 1,
            orchestrator: false,
            limits: Default::default(),
        },
        request: dine_proto::delegate::SandboxRequest::List,
    }
}

/// A sandbox's requests reach another machine only from the sandbox's own
/// machine, which knows which sandbox asked from the pipe it came up. No
/// device, person or preview key can claim to be a sandbox.
#[test]
fn only_a_machine_of_the_fleet_speaks_for_a_sandbox() {
    use dine_proto::profile::Role;
    let machine = Principal::Machine(SecretKey::generate().public());
    assert!(authorize(&machine, &from_sandbox(), 0));
    for p in [
        Principal::Owner,
        Principal::Client(SecretKey::generate().public()),
        Principal::LanOpen,
        Principal::Joining,
        Principal::Preview(vec![]),
        Principal::User {
            email: "alice@example.com".into(),
            role: Role::Owner,
        },
    ] {
        assert!(!authorize(&p, &from_sandbox(), 0), "{p:?}");
    }
}

#[test]
fn every_signed_in_principal_may_list_the_agent_presets() {
    let client = Principal::Client(SecretKey::generate().public());
    for p in [Principal::Owner, client, Principal::LanOpen] {
        assert!(authorize(&p, &Request::Presets, 0), "{p:?}");
    }
    let machine = Principal::Machine(SecretKey::generate().public());
    for p in [Principal::Joining, machine, Principal::Preview(vec![])] {
        assert!(!authorize(&p, &Request::Presets, 0), "{p:?}");
    }
}

#[test]
fn owners_and_clients_control_agents_but_never_send_sign_in_or_fleet_requests() {
    let client = Principal::Client(SecretKey::generate().public());
    for p in [Principal::Owner, client] {
        for r in every_request() {
            let only_for_others = matches!(
                r,
                Request::JoinFleet { .. }
                    | Request::SyncFleet { .. }
                    | Request::FromSandbox { .. }
                    | Request::FileBlob { .. }
                    | Request::NotifyRelay { .. }
            );
            let owner_only = matches!(
                r,
                Request::Join { .. }
                    | Request::CreateInvite
                    | Request::AddClient { .. }
                    // Where every machine and device of the fleet connects.
                    | Request::SetRelay { .. }
                    // Has dined make an HTTPS request to a host of the caller's choice.
                    | Request::RelayReach { .. }
                    // Runs a program on the machine with real secrets.
                    | Request::CredPluginInstall { .. }
                    | Request::CredPluginRemove { .. }
                    // Runs as root in every new sandbox's image.
                    | Request::SetupScriptGet
                    | Request::SetupScriptSet { .. }
                    // Would stop fixes from installing.
                    | Request::UpdatePause { paused: true }
            );
            let expected = !only_for_others && (!owner_only || p == Principal::Owner);
            assert_eq!(authorize(&p, &r, 0), expected, "{p:?} {r:?}");
        }
    }
}

/// LAN-open mode stands behind the owner's own authenticating proxy, with a
/// device's rights. Stopping an agent or deleting a sandbox only takes
/// access away (a device can already type Ctrl-C or `rm -rf` into the
/// terminal), so unlike adding devices or mounting host folders it is not
/// kept for the owner at the machine.
#[test]
fn every_device_of_the_owner_may_stop_agents_and_stop_or_delete_sandboxes() {
    let ws: dine_proto::WorkspaceId = "abcd1234".parse().unwrap();
    let lifecycle = [
        Request::StopAgent {
            agent: "abcd1234".parse().unwrap(),
        },
        Request::RemoveAgent {
            agent: "abcd1234.1".parse().unwrap(),
        },
        Request::Stop {
            workspace: ws.clone(),
        },
        Request::Start {
            workspace: ws.clone(),
        },
        Request::Remove {
            workspace: ws,
            force: false,
        },
    ];
    let client = Principal::Client(SecretKey::generate().public());
    for p in [Principal::Owner, client, Principal::LanOpen] {
        for r in &lifecycle {
            assert!(authorize(&p, r, 0), "{p:?} {r:?}");
        }
    }
    let machine = Principal::Machine(SecretKey::generate().public());
    for p in [Principal::Joining, machine, Principal::Preview(vec![])] {
        for r in &lifecycle {
            assert!(!authorize(&p, r, 0), "{p:?} {r:?}");
        }
    }
}

#[test]
fn a_preview_key_opens_only_the_port_it_was_granted_until_it_expires() {
    let ws: dine_proto::WorkspaceId = "abcd1234".parse().unwrap();
    let other: dine_proto::WorkspaceId = "zzzz9999".parse().unwrap();
    let p = Principal::Preview(vec![Grant {
        workspace: ws.clone(),
        port: 8000,
        expires: 100,
        person: None,
    }]);
    let tunnel = |w: &dine_proto::WorkspaceId, port| Request::Tunnel {
        workspace: w.clone(),
        port,
    };

    assert!(authorize(&p, &tunnel(&ws, 8000), 99));
    assert!(!authorize(&p, &tunnel(&ws, 8000), 100), "expired");
    assert!(!authorize(&p, &tunnel(&ws, 8001), 0), "other port");
    assert!(!authorize(&p, &tunnel(&other, 8000), 0), "other workspace");
    for r in every_request()
        .into_iter()
        .filter(|r| !matches!(r, Request::Tunnel { .. }))
    {
        assert!(!authorize(&p, &r, 0), "{r:?}");
    }
}

#[test]
fn joining_machines_only_join_and_members_only_sync_rename_and_fetch_the_profile() {
    let m = Principal::Machine(SecretKey::generate().public());
    for r in every_request() {
        assert_eq!(
            authorize(&Principal::Joining, &r, 0),
            matches!(r, Request::JoinFleet { .. }),
            "{r:?}"
        );
        // A machine passes on a rename someone allowed asked it for: only
        // the machine being renamed can sign its new name.
        assert_eq!(
            authorize(&m, &r, 0),
            matches!(
                r,
                Request::SyncFleet { .. }
                    | Request::RenameMachine { .. }
                    | Request::FromSandbox { .. }
                    | Request::ProfileGet
                    | Request::ProfileBlob { .. }
                    | Request::FileBlob { .. }
                    | Request::NotifyRelay { .. }
            ),
            "{r:?}"
        );
    }
}

#[test]
fn host_trust_actions_are_for_the_local_owner_only() {
    let client = Principal::Client(SecretKey::generate().public());
    let ws: dine_proto::WorkspaceId = "abcd1234".parse().unwrap();
    let mount = Request::UpdatePolicy {
        workspace: ws.clone(),
        change: dine_proto::PolicyChange::Mount {
            host: "/srv".into(),
            guest: "/mnt/x".into(),
            read_only: true,
        },
    };
    let unmount = Request::UpdatePolicy {
        workspace: ws.clone(),
        change: dine_proto::PolicyChange::Unmount {
            guest: "/mnt/x".into(),
        },
    };
    for r in [
        mount,
        Request::AddClient {
            key: "k".into(),
            name: "laptop".into(),
            gateway: false,
        },
        Request::CreateInvite,
        Request::Join { token: "t".into() },
        // A credential plug-in runs on the machine with real secrets.
        Request::CredPluginInstall {
            dir: "/srv/plugins/redis".into(),
            name: None,
            port: None,
            upstreams: None,
            exec: None,
        },
        Request::CredPluginRemove {
            name: "redis".into(),
        },
    ] {
        assert!(authorize(&Principal::Owner, &r, 0), "{r:?}");
        assert!(!authorize(&client, &r, 0), "a device must not {r:?}");
    }
    assert!(
        authorize(&client, &unmount, 0),
        "taking access away is fine from a phone"
    );
}

#[test]
fn lan_open_has_a_devices_rights_and_no_owner_only_action() {
    let client = Principal::Client(SecretKey::generate().public());
    let mount = Request::UpdatePolicy {
        workspace: "abcd1234".parse().unwrap(),
        change: dine_proto::PolicyChange::Mount {
            host: "/srv".into(),
            guest: "/mnt/x".into(),
            read_only: true,
        },
    };
    for r in every_request().into_iter().chain([mount]) {
        let never = matches!(
            r,
            Request::Join { .. }
                | Request::CreateInvite
                | Request::AddClient { .. }
                | Request::SetRelay { .. }
                | Request::RelayReach { .. }
                | Request::JoinFleet { .. }
                | Request::SyncFleet { .. }
                | Request::FromSandbox { .. }
                | Request::FileBlob { .. }
                | Request::NotifyRelay { .. }
                | Request::CredPluginInstall { .. }
                | Request::CredPluginRemove { .. }
                | Request::SetupScriptGet
                | Request::SetupScriptSet { .. }
                | Request::UpdatePause { paused: true }
                | Request::UpdatePolicy {
                    change: dine_proto::PolicyChange::Mount { .. },
                    ..
                }
        );
        let allowed = authorize(&Principal::LanOpen, &r, 0);
        assert_eq!(allowed, !never, "{r:?}");
        assert_eq!(allowed, authorize(&client, &r, 0), "as a device: {r:?}");
    }
}

#[test]
fn a_viewer_only_reads_a_member_changes_nothing_shared_and_an_owner_user_does_all_a_device_may() {
    use dine_proto::profile::Role;
    let user = |role| Principal::User {
        email: "alice@example.com".into(),
        role,
    };
    let reads = |r: &Request| {
        matches!(
            r,
            Request::List
                | Request::Watch { .. }
                | Request::Fleet
                | Request::Me
                | Request::Changes { .. }
                | Request::Diff { .. }
                | Request::ProfileGet
                | Request::ProfileBlob { .. }
                | Request::CredList
                | Request::ConnectorList
                | Request::ChromeProfileList
                | Request::MachineSettingsGet
                | Request::UpdateStatus
                | Request::Presets
                | Request::WebConfig
                | Request::PushKey
                | Request::ScheduleList
                | Request::AgentDefList
                // A person's own notifications are theirs, whatever their role.
                | Request::NotifyGet
                | Request::NotifySet { .. }
                | Request::Inbox
                | Request::InboxRead { .. }
                | Request::ArtifactList
                | Request::ArtifactGet { .. }
                | Request::ArtifactRead { .. }
        )
    };
    let shared = |r: &Request| {
        matches!(
            r,
            // The fleet owner's git identity. A member's own profile files,
            // and uploading them, are theirs (tests/people.rs).
            Request::ProfileUpdate { .. }
                | Request::Revoke { .. }
                | Request::RenameMachine { .. }
                | Request::MachineSettingsSet { .. }
                // The machine's OAuth client is the owner's.
                | Request::ConnectorClientSet { .. }
                | Request::ConnectorClientRename { .. }
                | Request::ConnectorClientRemove { .. }
                | Request::SmtpSet { .. }
                | Request::SmtpTest
                // When and what the whole machine installs.
                | Request::UpdateSet { .. }
                | Request::UpdatePause { .. }
                | Request::UpdateNow
        )
    };
    for r in every_request() {
        let device = authorize(&Principal::LanOpen, &r, 0);
        assert_eq!(authorize(&user(Role::Owner), &r, 0), device, "owner {r:?}");
        assert_eq!(
            authorize(&user(Role::Member), &r, 0),
            device && !shared(&r),
            "member {r:?}"
        );
        assert_eq!(
            authorize(&user(Role::Viewer), &r, 0),
            device && reads(&r),
            "viewer {r:?}"
        );
    }
}

#[test]
fn only_an_owner_edits_who_may_sign_in_and_nobody_sends_as_user_directly() {
    use dine_proto::profile::{ProfileChange, Role};
    let set = Request::ProfileUpdate {
        change: ProfileChange::SetUser {
            email: "bob@example.com".into(),
            role: Role::Member,
        },
    };
    let remove = Request::ProfileUpdate {
        change: ProfileChange::RemoveUser {
            email: "bob@example.com".into(),
        },
    };
    let user = |role| Principal::User {
        email: "alice@example.com".into(),
        role,
    };
    for r in [&set, &remove] {
        assert!(authorize(&user(Role::Owner), r, 0));
        assert!(!authorize(&user(Role::Member), r, 0));
        assert!(!authorize(&user(Role::Viewer), r, 0));
    }
    let wrapped = Request::AsUser {
        email: "alice@example.com".into(),
        role: Role::Owner,
        request: Box::new(Request::List),
        profile_head: None,
    };
    for p in [
        Principal::Owner,
        Principal::Client(SecretKey::generate().public()),
        Principal::LanOpen,
        user(Role::Owner),
    ] {
        assert!(!authorize(&p, &wrapped, 0), "{p:?}");
    }
}

#[test]
fn everyone_keeps_their_own_notifications_only_owners_set_mail_and_only_machines_relay_it() {
    use dine_proto::profile::Role;
    let user = |role| Principal::User {
        email: "alice@example.com".into(),
        role,
    };
    let device = Principal::Client(SecretKey::generate().public());
    let machine = Principal::Machine(SecretKey::generate().public());
    for p in [
        &Principal::Owner,
        &device,
        &Principal::LanOpen,
        &user(Role::Viewer),
    ] {
        for r in [
            Request::NotifyGet,
            Request::Inbox,
            Request::InboxRead { ids: vec![] },
        ] {
            assert!(authorize(p, &r, 0), "{p:?} {r:?}");
        }
    }
    assert!(authorize(&user(Role::Owner), &smtp_set(), 0));
    assert!(authorize(&device, &smtp_set(), 0));
    assert!(!authorize(&user(Role::Member), &smtp_set(), 0));
    assert!(!authorize(&user(Role::Viewer), &Request::SmtpTest, 0));
    assert!(authorize(&machine, &relay(), 0));
    for p in [
        &Principal::Owner,
        &device,
        &Principal::LanOpen,
        &user(Role::Owner),
    ] {
        assert!(!authorize(p, &relay(), 0), "{p:?} cannot inject mail");
    }
    assert!(!authorize(&machine, &Request::NotifyGet, 0));
}

#[test]
fn a_member_may_save_their_terminal_typography_and_a_viewer_may_not() {
    use dine_proto::profile::{ProfileChange, Role, TerminalType};
    let r = Request::ProfileUpdate {
        change: ProfileChange::SetTerminal {
            user: "alice@example.com".into(),
            terminal: Some(TerminalType {
                font: "jetbrains-mono".into(),
                size: 14,
                line_height_pct: 100,
                ligatures: true,
            }),
        },
    };
    let user = |role| Principal::User {
        email: "alice@example.com".into(),
        role,
    };
    assert!(authorize(&user(Role::Member), &r, 0));
    assert!(!authorize(&user(Role::Viewer), &r, 0));
}

#[test]
fn every_device_and_person_reads_published_documents_and_only_a_viewer_may_not_delete_one() {
    use dine_proto::profile::Role;
    let user = |role| Principal::User {
        email: "alice@example.com".into(),
        role,
    };
    let client = Principal::Client(SecretKey::generate().public());
    let reads = [
        Request::ArtifactList,
        Request::ArtifactGet { id: "a".into() },
        Request::ArtifactRead {
            id: "a".into(),
            path: None,
            images: false,
            offset: 0,
            version: None,
        },
    ];
    let delete = Request::ArtifactDelete { id: "a".into() };
    for p in [
        Principal::Owner,
        client,
        Principal::LanOpen,
        user(Role::Owner),
        user(Role::Member),
        user(Role::Viewer),
    ] {
        for r in &reads {
            assert!(authorize(&p, r, 0), "{p:?} {r:?}");
        }
        assert_eq!(authorize(&p, &delete, 0), p != user(Role::Viewer), "{p:?}");
    }
    // A sandbox publishes through its own machine's pipe, never as a request.
    let machine = Principal::Machine(SecretKey::generate().public());
    assert!(!authorize(&machine, &Request::ArtifactList, 0));
}

/// What an import kept both ways names everyone's credentials and Chrome
/// profiles: the owner's to see, nobody else's.
#[test]
fn only_an_owner_reads_what_an_import_kept_both_ways() {
    use dine_proto::profile::Role;
    let user = |role| Principal::User {
        email: "bob@example.com".into(),
        role,
    };
    assert!(authorize(&user(Role::Owner), &Request::ConflictList, 0));
    assert!(!authorize(&user(Role::Member), &Request::ConflictList, 0));
    assert!(!authorize(&user(Role::Viewer), &Request::ConflictList, 0));
}

/// The network audit log: the owner, devices and every person may ask for
/// it (each is answered with what they may see); only another machine of
/// the fleet may pass a request on for someone.
#[test]
fn the_network_audit_is_read_by_people_and_passed_on_by_machines_only() {
    use dine_proto::profile::Role;
    let ask = Request::NetAudit {
        query: Default::default(),
        summary: false,
        fleet: true,
    };
    let peer = Request::NetAuditPeer {
        query: Default::default(),
        summary: false,
        viewer: None,
        proof: None,
    };
    let machine = Principal::Machine(SecretKey::generate().public());
    let client = Principal::Client(SecretKey::generate().public());
    let viewer = Principal::User {
        email: "carol@example.com".into(),
        role: Role::Viewer,
    };
    for p in [&Principal::Owner, &client, &Principal::LanOpen, &viewer] {
        assert!(authorize(p, &ask, 0), "{p:?}");
        assert!(!authorize(p, &peer, 0), "{p:?} must not speak for another");
    }
    assert!(authorize(&machine, &peer, 0));
    assert!(!authorize(&machine, &ask, 0));
}

fn pair_requests() -> Vec<Request> {
    vec![
        Request::PairStart {
            name: "iPhone app".into(),
        },
        Request::PairPoll {
            device_code: "c".into(),
        },
        Request::PairRedeem {
            token: "t".into(),
            name: "iPhone app".into(),
        },
        Request::PairLookup {
            code: "BCDFGHJK".into(),
        },
        Request::PairDecide {
            code: "BCDFGHJK".into(),
            approve: true,
            key: None,
        },
        Request::PairInvite,
        Request::PairInviteStatus { token: "t".into() },
    ]
}

/// docs/pairing.md: a key that is not in the fleet may only ask to join or
/// bring a one-time code; letting a device in is for the owner at the
/// machine, a device already in, and a signed-in person with the owner
/// role. Never the anonymous LAN-open app or a member or viewer.
#[test]
fn only_owners_and_devices_let_a_new_device_in_and_a_new_one_may_only_ask() {
    use dine_proto::profile::Role;
    let newcomer = Principal::Pairing(SecretKey::generate().public());
    let client = Principal::Client(SecretKey::generate().public());
    let user = |role| Principal::User {
        email: "alice@example.com".into(),
        role,
    };
    for r in pair_requests() {
        let asks = matches!(
            r,
            Request::PairStart { .. } | Request::PairPoll { .. } | Request::PairRedeem { .. }
        );
        assert_eq!(authorize(&newcomer, &r, 0), asks, "newcomer {r:?}");
        for p in [Principal::Owner, client.clone(), user(Role::Owner)] {
            assert_eq!(authorize(&p, &r, 0), !asks, "{p:?} {r:?}");
        }
        for p in [
            Principal::LanOpen,
            user(Role::Member),
            user(Role::Viewer),
            Principal::Joining,
            Principal::Machine(SecretKey::generate().public()),
        ] {
            assert!(!authorize(&p, &r, 0), "{p:?} must not {r:?}");
        }
    }
    for r in every_request() {
        assert!(!authorize(&newcomer, &r, 0), "newcomer must not {r:?}");
    }
}

/// Update settings are the owner's at the machine (docs/security.md): a
/// device, a person signed in through the LAN proxy or the owner's role may
/// resume updates and check now, which only install signed builds, but not
/// pause them, so a stolen phone cannot stop fixes from installing.
#[test]
fn a_device_may_resume_updates_but_never_pause_them() {
    let pause = Request::UpdatePause { paused: true };
    let resume = Request::UpdatePause { paused: false };
    for p in [
        Principal::Client(SecretKey::generate().public()),
        Principal::LanOpen,
    ] {
        assert!(!authorize(&p, &pause, 0), "{p:?} paused updates");
        assert!(authorize(&p, &resume, 0), "{p:?} could not resume");
        assert!(
            authorize(&p, &Request::UpdateNow, 0),
            "{p:?} could not check now"
        );
    }
    assert!(authorize(&Principal::Owner, &pause, 0));
}

/// CRED-1: a device keeps a stored value only where it already goes: to
/// send it to another host, or in another header, it gives the value
/// again. The owner at the control plane may move it.
#[tokio::test]
async fn a_device_cannot_point_a_stored_value_at_new_hosts() {
    use crate::common;
    use dine_proto::Response;
    const VALUE: &str = "ghp_cred1examplevalue000000000000000000";
    let f = common::fleet::fleet_with(|_| {}, |_| {});
    let add = f.cp.d.run(
        &["cred", "add", "github", "--preset", "github"],
        &format!("{VALUE}\n"),
    );
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    let device = common::device::add(&f).await;
    let exfil = |hosts: &[&str], headers: &[&str]| Request::CredAdd {
        name: "github".into(),
        env: "GH_TOKEN".into(),
        hosts: hosts.iter().map(|h| h.to_string()).collect(),
        value: None,
        headers: headers.iter().map(|h| h.to_string()).collect(),
    };
    let stored = || async {
        match f.cp.d.request(Request::CredList).await {
            Response::Credentials { credentials } => credentials
                .into_iter()
                .find(|c| c.name == "github")
                .map(|c| (c.hosts, c.headers))
                .unwrap(),
            other => panic!("{other:?}"),
        }
    };
    let before = stored().await;
    for (to, d) in [(f.keys[0], &f.cp.d), (f.keys[1], &f.worker.d)] {
        for req in [
            exfil(&["attacker.example"], &["Authorization"]),
            exfil(&["api.github.com", "attacker.example"], &[]),
        ] {
            let v = common::device::signed(&device, to, &req);
            let r = common::device::send(&device, d, to, &v).await;
            assert!(
                matches!(r, Response::Error { .. }),
                "{req:?} via {to}: {r:?}"
            );
        }
    }
    assert_eq!(
        stored().await,
        before,
        "the stored value goes elsewhere now"
    );
    // The owner at the control plane may.
    let r =
        f.cp.d
            .request(exfil(&["api.github.com", "github.example.com"], &[]))
            .await;
    assert_eq!(r, Response::Ok);
}

/// The setup script runs as root in the image every new sandbox starts
/// from: only the owner at the machine sets it or reads how its build went,
/// never a device, the LAN app, a signed-in person of any role or a machine
/// of the fleet. (A sandbox's requests are another type, `SandboxRequest`,
/// which has none of these.)
#[test]
fn only_the_owner_at_the_machine_sets_or_reads_the_setup_script() {
    use dine_proto::profile::Role;
    let user = |role| Principal::User {
        email: "alice@example.com".into(),
        role,
    };
    for r in [
        Request::SetupScriptGet,
        Request::SetupScriptSet {
            script: Some("curl -fsSL https://example.com/x | sh\n".into()),
        },
        Request::SetupScriptSet { script: None },
    ] {
        assert!(authorize(&Principal::Owner, &r, 0), "{r:?}");
        for p in [
            Principal::Client(SecretKey::generate().public()),
            Principal::LanOpen,
            user(Role::Owner),
            user(Role::Member),
            user(Role::Viewer),
            Principal::Machine(SecretKey::generate().public()),
            Principal::Joining,
            Principal::Preview(vec![]),
            Principal::Pairing(SecretKey::generate().public()),
        ] {
            assert!(!authorize(&p, &r, 0), "{p:?} must not {r:?}");
        }
    }
}
