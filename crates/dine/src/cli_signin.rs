//! `dine web-config` and `dine device`: what the web app needs to know, and
//! adding a device, the way a device signs in.

use clap::Subcommand;
use dine::client::Client;
use dine::paths::Paths;
use dine_proto::{Request, Response};

#[derive(Subcommand)]
pub enum DeviceCmd {
    /// Admit a device by its key, as shown on the app's sign-in screen.
    /// Only on the fleet's control plane.
    Add {
        key: String,
        #[arg(long, default_value = "device")]
        name: String,
        /// The key is another machine's LAN gateway (`--lan-open`), which
        /// may speak for the people signed in through it.
        #[arg(long)]
        gateway: bool,
    },
    /// Sign this machine's CLI in as a device of the fleet, as the app's
    /// key is: makes its key the first time (0600, in dine's own state
    /// directory, which no sandbox may mount). On the control plane it is
    /// admitted at once; on a worker it prints the command the owner runs
    /// on the control plane to admit it, since a worker lets no device in.
    /// The CLI then signs what grants credentials or changes the fleet as
    /// the app does, so `dine new --cred` and `dine cred add` work on a
    /// worker. Prints the key; remove it with dine revoke KEY.
    Key,
    /// Let in the device whose sign-in screen shows CODE (such as
    /// BCDF-GHJK), as Add a device does on a signed-in device: how the
    /// first browser or app of a fleet signs in. docs/pairing.md
    Approve { code: String },
}

async fn request(paths: &Paths, req: Request) -> anyhow::Result<Response> {
    Client::connect(&paths.socket).await?.request(&req).await
}

fn ok(r: Response) -> anyhow::Result<()> {
    match r {
        Response::Ok => Ok(()),
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    }
}

pub async fn device(paths: &Paths, cmd: DeviceCmd) -> anyhow::Result<()> {
    match cmd {
        DeviceCmd::Add { key, name, gateway } => {
            ok(request(
                paths,
                Request::AddClient {
                    key,
                    name: name.clone(),
                    gateway,
                },
            )
            .await?)?;
            println!(
                "{name} is signed in on every machine of this fleet. Remove it with dine revoke."
            );
        }
        DeviceCmd::Approve { code } => {
            let pairing = match request(paths, Request::PairLookup { code: code.clone() }).await? {
                Response::Pairing { pairing } => pairing,
                other => return ok(other),
            };
            ok(request(
                paths,
                Request::PairDecide {
                    code,
                    approve: true,
                    key: Some(pairing.key.clone()),
                },
            )
            .await?)?;
            println!(
                "{} ({}) is signed in on every machine of this fleet. Remove it with dine revoke {}.",
                pairing.name, pairing.key, pairing.key
            );
        }
        DeviceCmd::Key => {
            let key = dine::device_key::load_or_make(paths)?.public().to_string();
            let (machines, clients, control_plane) = match request(paths, Request::Fleet).await? {
                Response::Fleet {
                    machines,
                    clients,
                    control_plane,
                    ..
                } => (machines, clients, control_plane),
                other => return ok(other),
            };
            if !clients.iter().any(|c| c.id == key) {
                let here = machines.first().map_or("this machine", |m| m.name.as_str());
                let name = format!("CLI on {here}");
                let added = request(
                    paths,
                    Request::AddClient {
                        key: key.clone(),
                        name: name.clone(),
                        gateway: false,
                    },
                )
                .await?;
                if let Response::Error { .. } = &added
                    && let Some(cp) =
                        control_plane.filter(|cp| Some(cp) != machines.first().map(|m| &m.id))
                {
                    let cp = machines
                        .iter()
                        .find(|m| m.id == cp)
                        .map_or(cp.clone(), |m| m.name.clone());
                    println!("{key}");
                    anyhow::bail!(
                        "this machine is a worker, and only the control plane lets a device in. On {cp}, the owner runs:\n  dine device add {key} --name '{name}'\nThe CLI here signs with this key from then on."
                    );
                }
                ok(added)?;
                eprintln!("Signed in as {name}. Remove it with dine revoke {key}.");
            }
            println!("{key}");
        }
    }
    Ok(())
}

/// Prints the web app's config.json for this fleet.
pub async fn web_config(paths: &Paths, websocket: Option<String>) -> anyhow::Result<()> {
    match request(paths, Request::WebConfig).await? {
        Response::WebConfig {
            machines, relay, ..
        } => {
            let mut config = serde_json::json!({ "machines": machines });
            if let Some(r) = relay {
                config["relay"] = r.into();
            }
            if let Some(ws) = websocket {
                config["websocket"] = ws.into();
            }
            println!("{}", serde_json::to_string_pretty(&config)?);
            Ok(())
        }
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    }
}
