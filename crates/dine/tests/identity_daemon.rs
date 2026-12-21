//! A real dined says whose each stored credential is in its list, found
//! when the value is stored, and forgets it when the value changes.

use dine::wire::{read_frame, write_frame};
use dine_proto::{CredentialInfo, IdentityKind, IdentityStatus, Request, Response};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use tokio::net::UnixStream;

struct Dined(Child);

impl Drop for Dined {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn home(name: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("dine-ident-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let data = home.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let key = iroh::SecretKey::generate();
    crate::common::plant_identity(&home, &key);
    let fleet = dine::fleet::Fleet::genesis(&key, "lab", "https://relay.example.net", 1);
    std::fs::write(data.join("fleet.json"), serde_json::to_vec(&fleet).unwrap()).unwrap();
    let msb = home.join("msb");
    std::fs::write(&msb, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&msb, std::fs::Permissions::from_mode(0o755)).unwrap();
    home
}

fn start(home: &Path) -> Dined {
    Dined(
        Command::new(env!("CARGO_BIN_EXE_dine"))
            .arg("daemon")
            .env("DINE_HOME", home)
            .env("DINE_GUEST", home.join("no-guest"))
            .env("DINE_BACKEND", "msb")
            .env("DINE_MSB", home.join("msb"))
            .env("MSB_HOME", home)
            .env("DINE_RELAY", "https://relay.example.net")
            .spawn()
            .unwrap(),
    )
}

async fn ask(home: &Path, req: &Request) -> Response {
    let sock = home.join("dined.sock");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut s = loop {
        match UnixStream::connect(&sock).await {
            Ok(s) => break s,
            Err(_) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await
            }
            Err(e) => panic!("dined did not start: {e}"),
        }
    };
    write_frame(&mut s, req).await.unwrap();
    read_frame(&mut s).await.unwrap()
}

async fn list(home: &Path) -> Vec<CredentialInfo> {
    match ask(home, &Request::CredList).await {
        Response::Credentials { credentials } => credentials,
        other => panic!("{other:?}"),
    }
}

fn store(value: &str) -> Request {
    Request::CredAdd {
        name: "openai".into(),
        env: "OPENAI_API_KEY".into(),
        hosts: vec!["api.openai.com".into()],
        value: Some(value.into()),
        headers: vec![],
    }
}

/// A key with no service to ask (OpenAI) shows its last characters, and
/// only those: the list never carries the value.
#[tokio::test]
async fn a_stored_key_is_listed_by_its_ending_and_a_new_value_changes_it() {
    let home = home("ending");
    let _d = start(&home);
    assert_eq!(
        ask(&home, &store("sk-proj-first-value-abcd")).await,
        Response::Ok
    );
    let c = list(&home).await.remove(0);
    let id = c.identity.clone().expect("checked when stored");
    assert_eq!(id.kind, IdentityKind::Key);
    assert_eq!(id.status, IdentityStatus::Unchecked);
    assert_eq!(id.ending.as_deref(), Some("abcd"));
    assert!(id.checked > 0);
    assert!(!serde_json::to_string(&c).unwrap().contains("first-value"));

    assert_eq!(
        ask(&home, &store("sk-proj-second-value-wxyz")).await,
        Response::Ok
    );
    let id = list(&home).await.remove(0).identity.unwrap();
    assert_eq!(id.ending.as_deref(), Some("wxyz"));

    assert_eq!(
        ask(
            &home,
            &Request::CredCheck {
                name: "openai".into()
            }
        )
        .await,
        Response::Ok
    );
    match ask(
        &home,
        &Request::CredCheck {
            name: "nope".into(),
        },
    )
    .await
    {
        Response::Error { message } => assert!(message.contains("no credential"), "{message}"),
        other => panic!("{other:?}"),
    }
}
