//! A device of the fleet (the app on a laptop or phone): its own key, added
//! as a client, reaching a machine directly and signing what grants.

use super::Dine;
use super::fleet::Fleet;
use dine_proto::{Request, Response};

/// A new device key, added to the fleet on the control plane, once the
/// worker knows it too.
pub async fn add(f: &Fleet) -> iroh::SecretKey {
    admit(f, false).await
}

/// A new sign-in gateway's key (another machine's `--lan-open`), which may
/// speak for the people signed in through it (`AsUser`), added as `add`.
#[allow(dead_code)]
pub async fn add_gateway(f: &Fleet) -> iroh::SecretKey {
    admit(f, true).await
}

async fn admit(f: &Fleet, gateway: bool) -> iroh::SecretKey {
    let key = iroh::SecretKey::generate();
    let r =
        f.cp.d
            .request(Request::AddClient {
                key: key.public().to_string(),
                name: "laptop".into(),
                gateway,
            })
            .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let r = send(
            &key,
            &f.worker.d,
            f.keys[1],
            &serde_json::to_value(Request::List).unwrap(),
        )
        .await;
        if !matches!(r, Response::Error { .. }) {
            return key;
        }
        assert!(
            std::time::Instant::now() < until,
            "the worker never knew the device: {r:?}\n{}",
            f.worker.d.log()
        );
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

/// `req` as the device sends it to machine `to`: signed when it grants.
pub fn signed(key: &iroh::SecretKey, to: iroh::PublicKey, req: &Request) -> serde_json::Value {
    let mut v = serde_json::to_value(req).unwrap();
    dine::grants::sign(key, &to.to_string(), None, &mut v);
    v
}

/// One request from the device to `d` (whose key is `to`), on the client ALPN.
pub async fn send(
    key: &iroh::SecretKey,
    d: &Dine,
    to: iroh::PublicKey,
    req: &serde_json::Value,
) -> Response {
    let ep = dine::net::client_endpoint(key.clone()).await.unwrap();
    let mut addr = iroh::EndpointAddr::new(to);
    for p in super::udp_ports(d.pid()) {
        addr = addr.with_ip_addr(([127, 0, 0, 1], p).into());
    }
    let conn = match ep.connect(addr, dine::net::CLIENT_ALPN).await {
        Ok(c) => c,
        Err(e) => {
            return Response::Error {
                message: format!("{e}"),
            };
        }
    };
    // A machine that does not know the key yet closes the connection
    // ("not a member"), sometimes before the stream opens: an answer
    // `add` waits out like any other refusal.
    let s = match dine::net::open_stream(&conn).await {
        Ok(s) => s,
        Err(e) => {
            return Response::Error {
                message: format!("{e:#}"),
            };
        }
    };
    match dine::client::Client::from_stream(s)
        .request_value(req)
        .await
    {
        Ok(r) => r,
        Err(e) => Response::Error {
            message: format!("{e:#}"),
        },
    }
}

/// `dine new ARGS` as the app on a device asks it of `d` (key `to`),
/// signed: repositories (https:// URLs), the prompt, `--agent`, `--cred`
/// (repeated), `--no-creds` and `--browser-profile`.
pub async fn new_agent(
    key: &iroh::SecretKey,
    d: &Dine,
    to: iroh::PublicKey,
    args: &[&str],
) -> dine_proto::AgentId {
    let mut projects = Vec::new();
    let mut prompt = None;
    let mut harness = dine_proto::Harness::Claude;
    let mut creds: Option<Vec<String>> = None;
    let mut chrome = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match *a {
            "--agent" => harness = dine_proto::Harness::from_cli(it.next().unwrap()),
            "--cred" => creds
                .get_or_insert_with(Vec::new)
                .push(it.next().unwrap().to_string()),
            "--no-creds" => creds = Some(Vec::new()),
            "--browser-profile" => chrome.push(it.next().unwrap().to_string()),
            url if url.starts_with("https://") => projects.push(dine_proto::ProjectSource::Git {
                url: url.into(),
                branch: None,
            }),
            p => prompt = Some(p.to_string()),
        }
    }
    let req = Request::New {
        projects,
        agent: dine_proto::AgentSpec { harness, prompt },
        credentials: creds,
        files: vec![],
        network: None,
        delegate: 0,
        browser_profiles: chrome,
        bare: None,
        tune: Default::default(),
    };
    match send(key, d, to, &signed(key, to, &req)).await {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}\n--- dined log ---\n{}", d.log()),
    }
}

/// A device of `f`, and `dine new ARGS` on its worker as that device asks it.
pub async fn new_on_worker(f: &Fleet, args: &[&str]) -> dine_proto::AgentId {
    let key = add(f).await;
    new_agent(&key, &f.worker.d, f.keys[1], args).await
}
