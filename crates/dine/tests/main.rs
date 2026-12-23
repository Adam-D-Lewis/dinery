//! Every integration test of dine, in one test binary: built and linked
//! once, and its tests run in parallel across files. Run one file's tests
//! with its module name as the filter: `cargo test -p dine --test it policy::`.

// Tests stand in for third-party servers and older builds with ring's
// classical provider (clippy.toml).
#![allow(clippy::disallowed_methods)]

mod common;
mod kube;
mod pg;
#[path = "../../dine-cred-plugin/tests/common/mod.rs"]
mod redis;
mod sshd;

mod activity;
mod admission;
mod agent_defs;
mod agent_login;
mod agentdef;
mod antigravity;
mod antigravity_session;
mod api_guard;
mod api_guard_sandbox;
mod app;
mod approvals;
mod approvals_daemon;
mod approvals_fleet;
mod approvals_slack;
mod artifacts;
mod authz;
mod avatar;
mod aws_access_key;
mod aws_connect_daemon;
mod aws_proxy;
mod aws_sts;
mod azure_cert;
mod azure_connect_daemon;
mod azure_identity;
mod azure_setup_daemon;
mod backend;
mod bare;
mod base_on_start;
mod blobs;
mod call_vapi;
mod calls;
mod calls_daemon;
mod changes;
mod chaos;
mod chat;
mod chat_daemon;
mod chat_live;
mod chatgpt_connect_daemon;
mod checkpoint;
mod chrome_profiles;
mod cli_resize;
mod cloud_accounts;
mod cloud_sandbox;
mod cloudflare_swap;
mod connect;
mod connect_callback;
mod connector_clients;
mod connectors_daemon;
mod control_plane;
mod cookie_jar;
mod cookie_proxy;
mod cred_display;
mod cred_plugin_host;
mod cred_plugin_sandbox;
mod cred_set_value;
mod dangling_secrets;
mod databases;
mod db_sandbox;
mod delegate;
mod deploy_gate;
mod deploy_smoke;
mod device_pairing;
mod device_use;
mod disk;
mod dns_binding;
mod e2e_activity;
mod e2e_browser;
mod e2e_changes;
mod e2e_chaos;
mod e2e_claude;
mod e2e_files;
mod e2e_fleet;
mod e2e_lifecycle;
mod e2e_no_secrets;
mod e2e_policy;
mod e2e_presets;
mod e2e_previews;
mod e2e_profile;
mod e2e_projects;
mod e2e_push;
mod e2e_relay;
mod e2e_resize;
mod e2e_restart;
mod e2e_schedules;
mod e2e_signin;
mod e2e_terminal;
mod e2e_tools;
mod egress_paths;
mod exposure;
mod finish_work;
mod first_run;
mod fleet;
mod fleet_sync;
mod gateway;
mod gcp_connect_daemon;
mod gcp_federation;
mod gcp_identity;
mod gcp_setup;
mod github;
mod github_api;
mod github_app;
mod github_app_daemon;
mod github_calls;
mod github_usage_daemon;
mod grant_records;
mod grants_durable;
mod guest_rollout;
mod guest_services;
mod gvisor;
mod gvisor_e2e;
mod gvisor_net_e2e;
mod gws_import;
mod handoff;
mod handoff_cred;
mod handoff_http;
mod harness;
mod host_setup;
mod identity;
mod identity_daemon;
mod isolation;
mod kube_clusters;
mod kube_proxy;
mod kube_sandbox;
mod kubeconfig;
mod lan;
mod lan_app;
mod lan_open;
mod lan_proxy;
mod lan_users;
mod listeners;
mod machine;
mod machine_daemon;
mod messages;
mod messages_taken;
mod models;
mod net_new;
mod net_relays;
mod new_rules;
mod no_secrets_inside;
mod notify_daemon;
mod notify_email;
mod notify_inbox;
mod notify_message;
mod notify_route;
mod notify_smtp;
mod notify_watch;
mod oauth;
mod oci;
mod open;
mod orchestrate;
mod orchestrator_reach;
mod osc;
mod pairing;
mod pause;
mod pause_rules;
mod people;
mod pg_guard;
mod pg_proxy;
mod plugin_import;
mod policy;
mod ports;
mod post_quantum;
mod presets;
mod preview_fleet;
mod preview_guide;
mod preview_host;
mod preview_path;
mod profile_import;
mod projects;
mod pulls;
mod push;
mod recovery;
mod relay_daemon;
mod relay_host;
mod relay_live;
mod remove_agent;
mod resize;
mod restart;
mod restart_invariants;
mod restart_model_calls;
mod restart_pid;
mod rolesanywhere;
mod sandbox;
mod schedule_time;
mod scope;
mod sealed_data;
mod secret_rules;
mod service_tls;
mod setup_script;
mod sprites;
mod ssh_agent;
mod ssh_broker;
mod ssh_key;
mod ssh_keys;
mod ssh_sandbox;
mod state_db;
mod state_version;
mod stopped_start;
mod stuck;
mod transcripts;
mod units;
mod unknown_request;
mod unmount;
mod update;
mod update_restart;
mod usage;
mod usage_watch;
mod vault;
mod voice_daemon;
mod voice_live;
mod watchdog;
mod wire;
mod work_pack;
mod work_pack_daemon;

/// With `autotests = false`, a test file is built only when it is a module
/// here: a new file left out would never run.
#[test]
fn every_test_file_is_a_module_of_this_binary() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let here = std::fs::read_to_string(dir.join("main.rs")).unwrap();
    let missing: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| {
            let name = e.unwrap().file_name().into_string().ok()?;
            let module = name.strip_suffix(".rs")?.to_owned();
            (module != "main" && !here.contains(&format!("\nmod {module};\n"))).then_some(name)
        })
        .collect();
    assert!(
        missing.is_empty(),
        "add `mod <name>;` to tests/main.rs for {missing:?}"
    );
}
