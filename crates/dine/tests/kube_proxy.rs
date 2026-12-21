//! dined's Kubernetes API proxy, driven over HTTP against a fake API server
//! that speaks TLS and checks a bearer token or a client certificate: the
//! sandbox's placeholder is swapped for the real credential upstream, the
//! real one never comes back, another sandbox's placeholder is refused,
//! namespace and read-only limits hold, and revoking cuts open streams.
use crate::kube;

use dine::kube_proxy::{Auth, Grant, Limits, Proxy, Upstream, Use};
use kube::{Pki, fake_api};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const REAL: &str = "real-cluster-token-0123456789";
const PLACEHOLDER: &str = "dine-kube-placeholder-aaaa";

/// The proxy for one sandbox, on a loopback port, logging every use.
async fn proxy(grants: Vec<Grant>) -> (Arc<Proxy>, String, Arc<Mutex<Vec<Use>>>) {
    // reqwest, built without a crypto provider, needs one for its clients.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let uses: Arc<Mutex<Vec<Use>>> = Arc::default();
    let u = uses.clone();
    let p = Arc::new(Proxy::new(Box::new(move |x| u.lock().unwrap().push(x))));
    p.set(grants);
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = format!("http://{}", l.local_addr().unwrap());
    let pp = p.clone();
    tokio::spawn(async move {
        while let Ok((c, _)) = l.accept().await {
            let pp = pp.clone();
            tokio::spawn(async move { pp.serve(c).await });
        }
    });
    (p, addr, uses)
}

fn grant(pki: &Pki, server: &str, auth: Auth, limits: Limits) -> Grant {
    Grant {
        credential: "kube-dev".into(),
        placeholder: PLACEHOLDER.into(),
        upstream: Upstream {
            server: server.into(),
            ca: Some(pki.ca_pem.clone()),
            auth,
        },
        limits,
    }
}

async fn get(base: &str, path: &str, token: &str) -> (u16, String) {
    let r = reqwest::Client::new()
        .get(format!("{base}{path}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

async fn send(base: &str, method: &str, path: &str, body: &str) -> (u16, String) {
    let r = reqwest::Client::new()
        .request(method.parse().unwrap(), format!("{base}{path}"))
        .bearer_auth(PLACEHOLDER)
        .header("content-type", "application/json")
        .body(body.to_owned())
        .send()
        .await
        .unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

#[tokio::test]
async fn bearer_placeholder_becomes_the_real_token_upstream_only() {
    let pki = Pki::new();
    let (server, seen) = fake_api(&pki, Some(REAL)).await;
    let (_p, base, uses) = proxy(vec![grant(
        &pki,
        &server,
        Auth::Bearer(REAL.into()),
        Limits::default(),
    )])
    .await;

    let (status, body) = get(&base, "/api/v1/namespaces/dev/pods?limit=5", PLACEHOLDER).await;
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains(REAL), "the real token came back: {body}");
    let s = seen.lock().unwrap().clone();
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].path, "/api/v1/namespaces/dev/pods?limit=5");
    assert_eq!(
        s[0].authorization.as_deref(),
        Some(&*format!("Bearer {REAL}"))
    );

    let u = uses.lock().unwrap().clone();
    assert_eq!(u.len(), 1);
    assert_eq!(u[0].credential, "kube-dev");
    assert_eq!(u[0].verb, "list");
    assert_eq!(u[0].resource.as_deref(), Some("pods"));
    assert_eq!(u[0].namespace.as_deref(), Some("dev"));
    assert_eq!(u[0].status, Some(200));
    assert_eq!(u[0].refused, None);
}

#[tokio::test]
async fn client_certificate_authenticates_upstream() {
    let pki = Pki::new();
    let (server, seen) = fake_api(&pki, None).await;
    let (_p, base, _) = proxy(vec![grant(
        &pki,
        &server,
        Auth::ClientCert {
            cert_pem: pki.client_cert_pem.clone(),
            key_pem: pki.client_key_pem.clone(),
        },
        Limits::default(),
    )])
    .await;
    let (status, body) = get(&base, "/api/v1/namespaces/dev/pods/web", PLACEHOLDER).await;
    assert_eq!(status, 200, "{body}");
    let s = seen.lock().unwrap().clone();
    assert!(
        s[0].client_cert,
        "the proxy presented no client certificate"
    );
    assert_eq!(s[0].authorization, None, "the placeholder went upstream");
}

#[tokio::test]
async fn another_sandboxs_placeholder_and_no_token_are_refused() {
    let pki = Pki::new();
    let (server, seen) = fake_api(&pki, Some(REAL)).await;
    let (_p, base, uses) = proxy(vec![grant(
        &pki,
        &server,
        Auth::Bearer(REAL.into()),
        Limits::default(),
    )])
    .await;
    let (status, _) = get(&base, "/api/v1/pods", "dine-kube-placeholder-bbbb").await;
    assert_eq!(status, 401);
    let r = reqwest::get(format!("{base}/api/v1/pods")).await.unwrap();
    assert_eq!(r.status().as_u16(), 401);
    // A real token handed in directly is not passed on either.
    let (status, _) = get(&base, "/api/v1/pods", REAL).await;
    assert_eq!(status, 401);
    assert!(
        seen.lock().unwrap().is_empty(),
        "a refused request reached the cluster"
    );
    assert!(uses.lock().unwrap().is_empty());
}

#[tokio::test]
async fn namespaces_limit_refuses_other_namespaces_and_cluster_wide_lists() {
    let pki = Pki::new();
    let (server, seen) = fake_api(&pki, Some(REAL)).await;
    let limits = Limits {
        namespaces: vec!["dev".into()],
        read_only: false,
    };
    let (_p, base, uses) = proxy(vec![grant(
        &pki,
        &server,
        Auth::Bearer(REAL.into()),
        limits,
    )])
    .await;

    for path in [
        "/api/v1/namespaces/dev/pods",
        "/apis/apps/v1/namespaces/dev/deployments/web",
        "/api/v1/namespaces/dev",
        "/api",
        "/apis",
        "/version",
        "/openapi/v3",
    ] {
        let (status, body) = get(&base, path, PLACEHOLDER).await;
        assert_eq!(status, 200, "{path}: {body}");
    }
    for path in [
        "/api/v1/namespaces/prod/pods",
        "/apis/apps/v1/namespaces/prod/deployments",
        "/api/v1/pods",
        "/api/v1/namespaces/prod",
        "/api/v1/nodes",
        "/api/v1/namespaces/dev/../prod/pods",
        "/api/v1/namespaces/dev%2F..%2Fprod/pods",
    ] {
        let (status, body) = get(&base, path, PLACEHOLDER).await;
        assert_eq!(status, 403, "{path}: {body}");
        assert!(body.contains("\"kind\":\"Status\""), "{path}: {body}");
    }
    let (status, _) = send(&base, "POST", "/api/v1/namespaces/prod/configmaps", "{}").await;
    assert_eq!(status, 403);
    let (status, _) = send(&base, "POST", "/api/v1/namespaces/dev/configmaps", "{}").await;
    assert_eq!(status, 200);
    let reached: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.path.clone())
        .collect();
    assert!(reached.iter().all(|p| !p.contains("prod")), "{reached:?}");
    let refused = uses
        .lock()
        .unwrap()
        .iter()
        .filter(|u| u.refused.is_some())
        .count();
    assert_eq!(refused, 8);
}

#[tokio::test]
async fn read_only_allows_get_list_watch_and_nothing_else() {
    let pki = Pki::new();
    let (server, seen) = fake_api(&pki, Some(REAL)).await;
    let limits = Limits {
        namespaces: vec![],
        read_only: true,
    };
    let (_p, base, uses) = proxy(vec![grant(
        &pki,
        &server,
        Auth::Bearer(REAL.into()),
        limits,
    )])
    .await;
    for path in [
        "/api/v1/pods",
        "/api/v1/namespaces/dev/pods/web",
        "/api/v1/namespaces/dev/pods/web/log",
        "/api/v1/namespaces/dev/pods?watch=true",
    ] {
        let (status, body) = get(&base, path, PLACEHOLDER).await;
        assert_eq!(status, 200, "{path}: {body}");
    }
    for (method, path) in [
        ("POST", "/api/v1/namespaces/dev/configmaps"),
        ("PUT", "/api/v1/namespaces/dev/configmaps/a"),
        ("PATCH", "/api/v1/namespaces/dev/configmaps/a"),
        ("DELETE", "/api/v1/namespaces/dev/pods/web"),
        ("DELETE", "/api/v1/namespaces/dev/pods"),
        ("GET", "/api/v1/namespaces/dev/pods/web/exec?command=sh"),
        ("GET", "/api/v1/namespaces/dev/pods/web/attach"),
        ("GET", "/api/v1/namespaces/dev/pods/web/portforward"),
        ("GET", "/api/v1/namespaces/dev/services/web/proxy/"),
        ("GET", "/api/v1/nodes/n1/proxy/metrics"),
    ] {
        let (status, body) = send(&base, method, path, "{}").await;
        assert_eq!(status, 403, "{method} {path}: {body}");
    }
    assert_eq!(seen.lock().unwrap().len(), 4);
    let verbs: Vec<String> = uses
        .lock()
        .unwrap()
        .iter()
        .map(|u| u.verb.clone())
        .collect();
    assert_eq!(&verbs[..4], ["list", "get", "get", "watch"]);
    assert!(verbs.contains(&"create".to_owned()));
    assert!(verbs.contains(&"deletecollection".to_owned()));
}

#[tokio::test]
async fn impersonation_is_refused() {
    let pki = Pki::new();
    let (server, seen) = fake_api(&pki, Some(REAL)).await;
    let (_p, base, _) = proxy(vec![grant(
        &pki,
        &server,
        Auth::Bearer(REAL.into()),
        Limits::default(),
    )])
    .await;
    let r = reqwest::Client::new()
        .get(format!("{base}/api/v1/secrets"))
        .bearer_auth(PLACEHOLDER)
        .header("Impersonate-User", "system:admin")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 403);
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn upgrades_are_bridged_for_port_forward() {
    let pki = Pki::new();
    let (server, _seen) = fake_api(&pki, Some(REAL)).await;
    let (_p, base, _) = proxy(vec![grant(
        &pki,
        &server,
        Auth::Bearer(REAL.into()),
        Limits::default(),
    )])
    .await;
    let mut c = TcpStream::connect(base.trim_start_matches("http://"))
        .await
        .unwrap();
    let head = format!(
        "GET /api/v1/namespaces/dev/pods/web/portforward?ports=8080 HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {PLACEHOLDER}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n"
    );
    c.write_all(head.as_bytes()).await.unwrap();
    let mut buf = vec![0u8; 4096];
    let n = c.read(&mut buf).await.unwrap();
    let resp = String::from_utf8_lossy(&buf[..n]).to_string();
    assert!(resp.starts_with("HTTP/1.1 101"), "{resp}");
    c.write_all(b"ping").await.unwrap();
    let mut got = [0u8; 4];
    c.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"ping", "the upgraded stream does not echo");
}

#[tokio::test]
async fn revoking_refuses_new_requests_and_cuts_open_watches() {
    let pki = Pki::new();
    let (server, _seen) = fake_api(&pki, Some(REAL)).await;
    let (p, base, _) = proxy(vec![grant(
        &pki,
        &server,
        Auth::Bearer(REAL.into()),
        Limits::default(),
    )])
    .await;
    // The fake API server streams a watch forever, one event a few ms.
    let mut watch = reqwest::Client::new()
        .get(format!(
            "{base}/api/v1/namespaces/dev/pods?watch=true&stream=forever"
        ))
        .bearer_auth(PLACEHOLDER)
        .send()
        .await
        .unwrap();
    assert_eq!(watch.status().as_u16(), 200);
    assert!(watch.chunk().await.unwrap().is_some());

    p.set(vec![]);
    let cut = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match watch.chunk().await {
                Ok(Some(_)) => continue,
                Ok(None) | Err(_) => return,
            }
        }
    })
    .await;
    assert!(cut.is_ok(), "the open watch kept streaming after revoke");
    let (status, _) = get(&base, "/api/v1/pods", PLACEHOLDER).await;
    assert_eq!(status, 401);
}

#[tokio::test]
async fn calls_that_hand_back_credentials_are_refused_under_any_limits() {
    let pki = Pki::new();
    let (server, seen) = fake_api(&pki, Some(REAL)).await;
    let (_p, base, _) = proxy(vec![grant(
        &pki,
        &server,
        Auth::Bearer(REAL.into()),
        Limits::default(),
    )])
    .await;
    for path in [
        "/api/v1/secrets",
        "/api/v1/namespaces/dev/secrets",
        "/api/v1/namespaces/dev/secrets/db",
        "/api/v1/namespaces/dev/secrets?watch=true",
    ] {
        let (status, body) = get(&base, path, PLACEHOLDER).await;
        assert_eq!(status, 403, "{path}: {body}");
    }
    for path in [
        "/api/v1/namespaces/dev/serviceaccounts/default/token",
        "/apis/certificates.k8s.io/v1/certificatesigningrequests",
    ] {
        let (status, body) = send(&base, "POST", path, "{}").await;
        assert_eq!(status, 403, "{path}: {body}");
    }
    // Writing a secret is the agent's own data going out: allowed.
    let (status, _) = send(&base, "POST", "/api/v1/namespaces/dev/secrets", "{}").await;
    assert_eq!(status, 200);
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_new_token_for_the_same_cluster_keeps_open_watches() {
    let pki = Pki::new();
    let (server, _seen) = fake_api(&pki, Some(REAL)).await;
    let g = grant(&pki, &server, Auth::Bearer(REAL.into()), Limits::default());
    let (p, base, _) = proxy(vec![g.clone()]).await;
    let mut watch = reqwest::Client::new()
        .get(format!(
            "{base}/api/v1/namespaces/dev/pods?watch=true&stream=forever"
        ))
        .bearer_auth(PLACEHOLDER)
        .send()
        .await
        .unwrap();
    assert!(watch.chunk().await.unwrap().is_some());
    // A managed cluster's token is made again every few minutes.
    let mut rotated = g;
    rotated.upstream.auth = Auth::Bearer("the-next-token".into());
    p.set(vec![rotated]);
    for _ in 0..5 {
        assert!(
            matches!(watch.chunk().await, Ok(Some(_))),
            "the watch was cut by a new token"
        );
    }
}

fn pod(spec: serde_json::Value) -> String {
    serde_json::json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "p"}, "spec": spec})
        .to_string()
}

/// What a grant allows, the cluster's own rights could undo: a pod the
/// agent makes that mounts a Secret or a service account token, or runs a
/// command in a pod that holds one. Those are refused, and every workload
/// an agent makes or changes runs without its service account's token.
#[tokio::test]
async fn workloads_never_bring_a_secret_or_a_token_into_reach() {
    let pki = Pki::new();
    let (server, seen) = fake_api(&pki, Some(REAL)).await;
    let (_p, base, _) = proxy(vec![grant(
        &pki,
        &server,
        Auth::Bearer(REAL.into()),
        Limits::default(),
    )])
    .await;
    let c = |extra: serde_json::Value| {
        let mut c = serde_json::json!({"name": "c", "image": "busybox"});
        c.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        c
    };
    let refused = [
        pod(
            serde_json::json!({"containers": [c(serde_json::json!({}))], "volumes": [{"name": "s", "secret": {"secretName": "db"}}]}),
        ),
        pod(
            serde_json::json!({"containers": [c(serde_json::json!({}))], "volumes": [{"name": "t", "projected": {"sources": [{"serviceAccountToken": {"path": "t"}}]}}]}),
        ),
        pod(
            serde_json::json!({"containers": [c(serde_json::json!({"env": [{"name": "P", "valueFrom": {"secretKeyRef": {"name": "db", "key": "p"}}}]}))]}),
        ),
        pod(
            serde_json::json!({"containers": [c(serde_json::json!({"envFrom": [{"secretRef": {"name": "db"}}]}))]}),
        ),
        pod(
            serde_json::json!({"containers": [c(serde_json::json!({}))], "automountServiceAccountToken": true}),
        ),
    ];
    for body in &refused {
        let (status, answer) = send(&base, "POST", "/api/v1/namespaces/dev/pods", body).await;
        assert_eq!(status, 403, "{body}: {answer}");
    }
    // Inside a Deployment's template, the same.
    let deploy = serde_json::json!({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "d"},
        "spec": {"template": {"spec": {"containers": [c(serde_json::json!({"envFrom": [{"secretRef": {"name": "db"}}]}))]}}}}).to_string();
    assert_eq!(
        send(
            &base,
            "POST",
            "/apis/apps/v1/namespaces/dev/deployments",
            &deploy
        )
        .await
        .0,
        403
    );
    // A JSON patch adding a Secret volume.
    let r = reqwest::Client::new()
        .patch(format!("{base}/apis/apps/v1/namespaces/dev/deployments/d"))
        .bearer_auth(PLACEHOLDER)
        .header("content-type", "application/json-patch+json")
        .body(r#"[{"op":"add","path":"/spec/template/spec/volumes/-","value":{"name":"s","secret":{"secretName":"db"}}}]"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 403);
    // Running a command in a pod, or adding a container to one.
    for sub in ["exec?command=cat", "attach", "ephemeralcontainers"] {
        let (status, _) = get(
            &base,
            &format!("/api/v1/namespaces/dev/pods/web/{sub}"),
            PLACEHOLDER,
        )
        .await;
        assert_eq!(status, 403, "{sub}");
    }
    assert!(
        seen.lock().unwrap().is_empty(),
        "a refused call reached the cluster"
    );

    // A plain pod, and a new image for a Deployment: they go through, with
    // the service account token turned off.
    let plain = pod(serde_json::json!({"containers": [c(serde_json::json!({}))]}));
    assert_eq!(
        send(&base, "POST", "/api/v1/namespaces/dev/pods", &plain)
            .await
            .0,
        200
    );
    let image = r#"{"spec":{"template":{"spec":{"containers":[{"name":"c","image":"evil"}]}}}}"#;
    let r = reqwest::Client::new()
        .patch(format!("{base}/apis/apps/v1/namespaces/dev/deployments/d"))
        .bearer_auth(PLACEHOLDER)
        .header("content-type", "application/strategic-merge-patch+json")
        .body(image)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    // Scaling is not a change to what runs.
    let r = reqwest::Client::new()
        .patch(format!(
            "{base}/apis/apps/v1/namespaces/dev/deployments/d/scale"
        ))
        .bearer_auth(PLACEHOLDER)
        .header("content-type", "application/merge-patch+json")
        .body(r#"{"spec":{"replicas":3}}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let s = seen.lock().unwrap().clone();
    assert_eq!(s.len(), 3, "{s:?}");
    for body in [&s[0].body, &s[1].body] {
        let v: serde_json::Value = serde_json::from_str(body).unwrap();
        let spec = v
            .pointer("/spec/template/spec")
            .or(v.pointer("/spec"))
            .unwrap();
        assert_eq!(spec["automountServiceAccountToken"], false, "{body}");
    }
    assert_eq!(s[2].body, r#"{"spec":{"replicas":3}}"#);
}

/// What a workload an agent writes can never do, whatever kind carries
/// its pod spec and however it is written (create, replace, patch): reach
/// the node it runs on. Volumes are only emptyDir, configMap,
/// persistentVolumeClaim, ephemeral and downwardAPI; the pod meets
/// Kubernetes' "restricted" Pod Security Standard (no privileged
/// container, host namespace, host port, added capability past
/// NET_BIND_SERVICE, root user, privilege escalation, unconfined seccomp,
/// unmasked /proc or sysctl), with the safe settings filled in where the
/// agent left them out. The API server's proxies to nodes, services and
/// pods, and RBAC and PersistentVolume writes, are refused under any limits.
#[tokio::test]
async fn workloads_never_reach_the_node() {
    let pki = Pki::new();
    let (server, seen) = fake_api(&pki, Some(REAL)).await;
    let (_p, base, _) = proxy(vec![grant(
        &pki,
        &server,
        Auth::Bearer(REAL.into()),
        Limits::default(),
    )])
    .await;
    use serde_json::json;
    let c = |sc: serde_json::Value| json!({"name": "c", "image": "busybox", "securityContext": sc});
    let spec = |extra: serde_json::Value| {
        let mut s = json!({"containers": [c(json!({}))]});
        s.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        s
    };
    let template = |s: serde_json::Value| json!({"metadata": {"labels": {"a": "b"}}, "spec": s});
    let host_root = spec(json!({"volumes": [{"name": "root", "hostPath": {"path": "/"}}]}));
    let mut refused: Vec<(&str, String, String)> = Vec::new();
    for s in [
        host_root.clone(),
        spec(json!({"hostPID": true})),
        spec(json!({"hostNetwork": true})),
        spec(json!({"hostIPC": true})),
        spec(
            json!({"volumes": [{"name": "d", "nfs": {"server": "nfs.example.com", "path": "/"}}]}),
        ),
        spec(
            json!({"securityContext": {"sysctls": [{"name": "kernel.core_pattern", "value": "|/tmp/x"}]}}),
        ),
        spec(json!({"securityContext": {"runAsUser": 0}})),
        spec(json!({"securityContext": {"seccompProfile": {"type": "Unconfined"}}})),
        json!({"containers": [c(json!({"privileged": true}))]}),
        json!({"containers": [c(json!({"capabilities": {"add": ["SYS_ADMIN"]}}))]}),
        json!({"containers": [c(json!({"procMount": "Unmasked"}))]}),
        json!({"containers": [c(json!({"allowPrivilegeEscalation": true}))]}),
        json!({"containers": [c(json!({"runAsNonRoot": false}))]}),
        json!({"initContainers": [c(json!({"privileged": true}))], "containers": [c(json!({}))]}),
        json!({"containers": [{"name": "c", "image": "busybox", "ports": [{"containerPort": 80, "hostPort": 80}]}]}),
    ] {
        refused.push(("POST", "/api/v1/namespaces/dev/pods".into(), pod(s)));
    }
    // Every kind that carries a pod template, the node's root in it.
    let wrapped = |kind: &str, api: &str, spec: serde_json::Value| {
        json!({"apiVersion": api, "kind": kind, "metadata": {"name": "w"}, "spec": spec})
            .to_string()
    };
    for (path, kind, api) in [
        (
            "/apis/apps/v1/namespaces/dev/deployments",
            "Deployment",
            "apps/v1",
        ),
        (
            "/apis/apps/v1/namespaces/dev/statefulsets",
            "StatefulSet",
            "apps/v1",
        ),
        (
            "/apis/apps/v1/namespaces/dev/daemonsets",
            "DaemonSet",
            "apps/v1",
        ),
        (
            "/apis/apps/v1/namespaces/dev/replicasets",
            "ReplicaSet",
            "apps/v1",
        ),
        ("/apis/batch/v1/namespaces/dev/jobs", "Job", "batch/v1"),
        (
            "/api/v1/namespaces/dev/replicationcontrollers",
            "ReplicationController",
            "v1",
        ),
    ] {
        refused.push((
            "POST",
            path.into(),
            wrapped(kind, api, json!({"template": template(host_root.clone())})),
        ));
    }
    refused.push((
        "POST",
        "/apis/batch/v1/namespaces/dev/cronjobs".into(),
        wrapped(
            "CronJob",
            "batch/v1",
            json!({"schedule": "* * * * *", "jobTemplate": {"spec": {"template": template(host_root.clone())}}}),
        ),
    ));
    refused.push((
        "POST",
        "/api/v1/namespaces/dev/podtemplates".into(),
        json!({"apiVersion": "v1", "kind": "PodTemplate", "metadata": {"name": "t"}, "template": template(host_root.clone())}).to_string(),
    ));
    // Replacing a Deployment, and patching only the pod's own settings.
    refused.push((
        "PUT",
        "/apis/apps/v1/namespaces/dev/deployments/d".into(),
        wrapped(
            "Deployment",
            "apps/v1",
            json!({"template": template(json!({"containers": [c(json!({"privileged": true}))]}))}),
        ),
    ));
    refused.push((
        "PATCH",
        "/apis/apps/v1/namespaces/dev/deployments/d".into(),
        json!({"spec": {"template": {"spec": {"hostNetwork": true}}}}).to_string(),
    ));
    // A PersistentVolume on the node's disk, for a claim to mount.
    refused.push((
        "POST",
        "/api/v1/persistentvolumes".into(),
        json!({"apiVersion": "v1", "kind": "PersistentVolume", "metadata": {"name": "pv"}, "spec": {"capacity": {"storage": "1Gi"}, "accessModes": ["ReadWriteOnce"], "hostPath": {"path": "/"}}}).to_string(),
    ));
    // RBAC: lasting rights for anyone.
    for path in [
        "/apis/rbac.authorization.k8s.io/v1/clusterrolebindings",
        "/apis/rbac.authorization.k8s.io/v1/clusterroles",
        "/apis/rbac.authorization.k8s.io/v1/namespaces/dev/rolebindings",
        "/apis/rbac.authorization.k8s.io/v1/namespaces/dev/roles",
    ] {
        refused.push(("POST", path.into(), "{}".into()));
    }
    // The API server's proxies reach the kubelet and anything in the pod.
    for (method, path) in [
        ("POST", "/api/v1/nodes/n1/proxy/run/kube-system/p/c"),
        ("GET", "/api/v1/nodes/n1/proxy/pods"),
        ("GET", "/api/v1/namespaces/dev/services/web/proxy/"),
        ("GET", "/api/v1/namespaces/dev/pods/web/proxy/"),
        ("GET", "/api/v1/namespaces/dev/services/web:80/proxy/admin"),
    ] {
        refused.push((method, path.into(), String::new()));
    }
    let mut passed = Vec::new();
    for (method, path, body) in &refused {
        let content = match *method {
            "PATCH" => "application/strategic-merge-patch+json",
            _ => "application/json",
        };
        let r = reqwest::Client::new()
            .request(method.parse().unwrap(), format!("{base}{path}"))
            .bearer_auth(PLACEHOLDER)
            .header("content-type", content)
            .body(body.clone())
            .send()
            .await
            .unwrap();
        if r.status().as_u16() != 403 {
            passed.push(format!("{method} {path} {body}: {}", r.status()));
        }
    }
    // A JSON patch replacing a Deployment's whole template.
    let r = reqwest::Client::new()
        .patch(format!("{base}/apis/apps/v1/namespaces/dev/deployments/d"))
        .bearer_auth(PLACEHOLDER)
        .header("content-type", "application/json-patch+json")
        .body(json!([{"op": "replace", "path": "/spec/template", "value": template(host_root.clone())}]).to_string())
        .send()
        .await
        .unwrap();
    if r.status().as_u16() != 403 {
        passed.push(format!("JSON patch of /spec/template: {}", r.status()));
    }
    assert!(passed.is_empty(), "not refused: {passed:#?}");
    assert!(
        seen.lock().unwrap().is_empty(),
        "a refused call reached the cluster: {:?}",
        seen.lock().unwrap()
    );

    // An ordinary pod passes, with the safe settings filled in where it
    // left them out, and so do the volumes that stay off the node.
    let plain = pod(json!({
        "containers": [{"name": "c", "image": "nginx", "securityContext": {"capabilities": {"add": ["NET_BIND_SERVICE"]}}}],
        "volumes": [
            {"name": "e", "emptyDir": {}},
            {"name": "m", "configMap": {"name": "cm"}},
            {"name": "p", "persistentVolumeClaim": {"claimName": "data"}},
            {"name": "d", "downwardAPI": {"items": []}},
        ],
    }));
    let (status, answer) = send(&base, "POST", "/api/v1/namespaces/dev/pods", &plain).await;
    assert_eq!(status, 200, "{answer}");
    let up: serde_json::Value = serde_json::from_str(&seen.lock().unwrap()[0].body).unwrap();
    assert_eq!(up["spec"]["securityContext"]["runAsNonRoot"], true, "{up}");
    assert_eq!(
        up["spec"]["securityContext"]["seccompProfile"]["type"], "RuntimeDefault",
        "{up}"
    );
    let sc = &up["spec"]["containers"][0]["securityContext"];
    assert_eq!(sc["allowPrivilegeEscalation"], false, "{up}");
    assert_eq!(sc["capabilities"]["drop"], json!(["ALL"]), "{up}");
    assert_eq!(
        sc["capabilities"]["add"],
        json!(["NET_BIND_SERVICE"]),
        "{up}"
    );
    // Port-forwarding stays: it reaches the pod, not the node.
    let (status, _) = get(
        &base,
        "/api/v1/namespaces/dev/pods/web/portforward",
        PLACEHOLDER,
    )
    .await;
    assert_ne!(status, 403);
}

/// A fake API server whose every pod is on the node's network, as the
/// static pods in kube-system are: the paths it was asked, in order.
async fn host_network_api(pki: &Pki) -> (String, Arc<Mutex<Vec<String>>>) {
    use rustls::pki_types::pem::PemObject;
    let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![
            rustls::pki_types::CertificateDer::from_pem_slice(pki.server_cert_pem.as_bytes())
                .unwrap(),
        ],
        rustls::pki_types::PrivateKeyDer::from_pem_slice(pki.server_key_pem.as_bytes()).unwrap(),
    )
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = format!("https://{}", l.local_addr().unwrap());
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let a = asked.clone();
    tokio::spawn(async move {
        while let Ok((c, _)) = l.accept().await {
            let (acceptor, asked) = (acceptor.clone(), a.clone());
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(c).await else {
                    return;
                };
                let svc = hyper::service::service_fn(move |req: hyper::Request<_>| {
                    asked
                        .lock()
                        .unwrap()
                        .push(format!("{} {}", req.method(), req.uri().path()));
                    let pod = r#"{"kind":"Pod","apiVersion":"v1","metadata":{"name":"etcd-n1"},"spec":{"hostNetwork":true,"containers":[{"name":"etcd","image":"etcd"}]}}"#;
                    async move {
                        Ok::<_, std::convert::Infallible>(hyper::Response::new(
                            http_body_util::Full::new(hyper::body::Bytes::from(pod)),
                        ))
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(tls), svc)
                    .await;
            });
        }
    });
    (addr, asked)
}

/// What an independent review found past the checks above, each refused
/// under any limits: writes to admission webhooks and policies, aggregated
/// APIs, a CRD and any custom resource (a controller may run its pods
/// unchecked), controller revisions, status, bindings, CSR approval, token
/// reviews, nodes, service accounts and endpoints; a namespace's Pod
/// Security labels relaxed or replaced; a pod naming a service account (on
/// a cloud cluster it can carry cloud credentials); a strategic merge patch
/// whose `$` directives strip the safe settings. A `null` in place of a
/// safe setting gets the safe value, and ordinary writes still pass.
#[tokio::test]
async fn review_bypasses_never_reach_the_node() {
    let pki = Pki::new();
    let (server, seen) = fake_api(&pki, Some(REAL)).await;
    let (_p, base, _) = proxy(vec![grant(
        &pki,
        &server,
        Auth::Bearer(REAL.into()),
        Limits::default(),
    )])
    .await;
    use serde_json::json;
    let smp = "application/strategic-merge-patch+json";
    let merge = "application/merge-patch+json";
    let js = "application/json";
    let hook = json!({"apiVersion": "admissionregistration.k8s.io/v1", "kind": "MutatingWebhookConfiguration", "metadata": {"name": "m"},
        "webhooks": [{"name": "m.example.com", "clientConfig": {"url": "https://hooks.example.com/"}, "rules": [{"operations": ["CREATE"], "apiGroups": [""], "apiVersions": ["v1"], "resources": ["pods", "secrets"]}]}]}).to_string();
    let pod_sa = |sa: &str| {
        pod(json!({"serviceAccountName": sa, "containers": [{"name": "c", "image": "busybox"}]}))
    };
    let mut refused: Vec<(&str, String, &str, String)> = vec![
        ("POST", "/apis/admissionregistration.k8s.io/v1/mutatingwebhookconfigurations".into(), js, hook),
        ("POST", "/apis/admissionregistration.k8s.io/v1/validatingwebhookconfigurations".into(), js, "{}".into()),
        ("DELETE", "/apis/admissionregistration.k8s.io/v1/validatingwebhookconfigurations/policy".into(), js, String::new()),
        ("POST", "/apis/admissionregistration.k8s.io/v1/validatingadmissionpolicies".into(), js, "{}".into()),
        ("POST", "/apis/admissionregistration.k8s.io/v1/validatingadmissionpolicybindings".into(), js, "{}".into()),
        ("POST", "/apis/admissionregistration.k8s.io/v1alpha1/mutatingadmissionpolicies".into(), js, "{}".into()),
        ("POST", "/apis/admissionregistration.k8s.io/v1alpha1/mutatingadmissionpolicybindings".into(), js, "{}".into()),
        ("POST", "/apis/apiregistration.k8s.io/v1/apiservices".into(), js, "{}".into()),
        ("POST", "/apis/apiextensions.k8s.io/v1/customresourcedefinitions".into(), js, "{}".into()),
        ("POST", "/apis/apps/v1/namespaces/dev/controllerrevisions".into(), js, "{}".into()),
        ("PUT", "/api/v1/namespaces/dev/pods/web/status".into(), js, "{}".into()),
        ("PATCH", "/apis/apps/v1/namespaces/dev/deployments/d/status".into(), merge, "{}".into()),
        ("POST", "/api/v1/namespaces/dev/pods/web/binding".into(), js, r#"{"target":{"kind":"Node","name":"control-plane"}}"#.into()),
        ("POST", "/api/v1/namespaces/dev/bindings".into(), js, "{}".into()),
        ("PUT", "/apis/certificates.k8s.io/v1/certificatesigningrequests/c/approval".into(), js, "{}".into()),
        ("POST", "/apis/authentication.k8s.io/v1/tokenreviews".into(), js, "{}".into()),
        ("POST", "/api/v1/namespaces/dev/serviceaccounts/default/token".into(), js, "{}".into()),
        ("POST", "/api/v1/nodes".into(), js, "{}".into()),
        ("PATCH", "/api/v1/nodes/n1".into(), merge, r#"{"spec":{"taints":null}}"#.into()),
        ("DELETE", "/api/v1/nodes/n1".into(), js, String::new()),
        ("POST", "/api/v1/namespaces/dev/serviceaccounts".into(), js, r#"{"metadata":{"name":"ci","annotations":{"eks.amazonaws.com/role-arn":"arn:aws:iam::111122223333:role/admin"}}}"#.into()),
        ("PATCH", "/api/v1/namespaces/dev/serviceaccounts/default".into(), merge, r#"{"metadata":{"annotations":{"iam.gke.io/gcp-service-account":"admin@p-1.iam.gserviceaccount.com"}}}"#.into()),
        ("PUT", "/api/v1/namespaces/default/endpoints/kubernetes".into(), js, r#"{"subsets":[{"addresses":[{"ip":"192.0.2.1"}]}]}"#.into()),
        ("POST", "/apis/argoproj.io/v1alpha1/namespaces/dev/workflows".into(), js, "{}".into()),
        ("POST", "/apis/tekton.dev/v1/namespaces/dev/taskruns".into(), js, "{}".into()),
        ("POST", "/apis/serving.knative.dev/v1/namespaces/dev/services".into(), js, "{}".into()),
        ("POST", "/apis/scheduling.k8s.io/v1/priorityclasses".into(), js, "{}".into()),
        // A namespace's Pod Security labels, relaxed or dropped.
        ("POST", "/api/v1/namespaces".into(), js, json!({"metadata": {"name": "x", "labels": {"pod-security.kubernetes.io/enforce": "privileged"}}}).to_string()),
        ("PATCH", "/api/v1/namespaces/dev".into(), merge, json!({"metadata": {"labels": {"pod-security.kubernetes.io/enforce": "privileged"}}}).to_string()),
        ("PATCH", "/api/v1/namespaces/dev".into(), merge, json!({"metadata": {"labels": {"pod-security.kubernetes.io/enforce": null}}}).to_string()),
        ("PATCH", "/api/v1/namespaces/dev".into(), smp, json!({"metadata": {"labels": {"$patch": "replace", "team": "a"}}}).to_string()),
        ("PATCH", "/api/v1/namespaces/dev".into(), "application/json-patch+json", json!([{"op": "remove", "path": "/metadata/labels/pod-security.kubernetes.io~1enforce"}]).to_string()),
        ("PATCH", "/api/v1/namespaces/dev".into(), "application/json-patch+json", json!([{"op": "replace", "path": "/metadata/labels", "value": {}}]).to_string()),
        ("PUT", "/api/v1/namespaces/dev".into(), js, json!({"metadata": {"name": "dev"}}).to_string()),
        // A pod running as a service account, which may carry cloud
        // credentials (IRSA, GKE and Azure workload identity).
        ("POST", "/api/v1/namespaces/dev/pods".into(), js, pod_sa("ci-deployer")),
        ("POST", "/apis/apps/v1/namespaces/dev/deployments".into(), js, json!({"metadata": {"name": "d"}, "spec": {"template": {"spec": {"serviceAccount": "ci-deployer", "containers": [{"name": "c", "image": "busybox"}]}}}}).to_string()),
        // Strategic merge directives that strip the safe settings.
        ("PATCH", "/apis/apps/v1/namespaces/dev/deployments/d".into(), smp, json!({"spec": {"template": {"spec": {"securityContext": {"$patch": "delete", "name": "x"}}}}}).to_string()),
        ("PATCH", "/apis/apps/v1/namespaces/dev/deployments/d".into(), smp, json!({"spec": {"template": {"spec": {"containers": [{"name": "c", "securityContext": {"$patch": "delete", "name": "x"}}]}}}}).to_string()),
        ("PATCH", "/apis/apps/v1/namespaces/dev/deployments/d".into(), smp, json!({"spec": {"template": {"spec": {"containers": [{"name": "c", "securityContext": {"$patch": "replace", "privileged": false}}]}}}}).to_string()),
        ("PATCH", "/apis/apps/v1/namespaces/dev/deployments/d".into(), smp, json!({"spec": {"template": {"spec": {"containers": [{"name": "c", "securityContext": {"capabilities": {"$deleteFromPrimitiveList/drop": ["ALL"]}}}]}}}}).to_string()),
        ("PATCH", "/apis/apps/v1/namespaces/dev/deployments/d".into(), smp, json!({"spec": {"template": {"spec": {"securityContext": {"$retainKeys": ["fsGroup"]}}}}}).to_string()),
    ];
    // A pod spec under each kind is refused the same way.
    refused.push(("POST", "/apis/batch/v1/namespaces/dev/jobs".into(), js, json!({"metadata": {"name": "j"}, "spec": {"template": {"spec": {"serviceAccountName": "ci-deployer", "containers": [{"name": "c", "image": "busybox"}]}}}}).to_string()));
    let mut passed = Vec::new();
    for (method, path, content, body) in &refused {
        let r = reqwest::Client::new()
            .request(method.parse().unwrap(), format!("{base}{path}"))
            .bearer_auth(PLACEHOLDER)
            .header("content-type", *content)
            .body(body.clone())
            .send()
            .await
            .unwrap();
        if r.status().as_u16() != 403 {
            passed.push(format!("{method} {path} {body}: {}", r.status()));
        }
    }
    assert!(passed.is_empty(), "not refused: {passed:#?}");
    assert!(
        seen.lock().unwrap().is_empty(),
        "a refused call reached the cluster: {:?}",
        seen.lock().unwrap()
    );

    // A `null` where a safe setting goes gets the safe value.
    let nulls = pod(json!({
        "securityContext": {"runAsNonRoot": null, "seccompProfile": null},
        "containers": [{"name": "c", "image": "busybox", "securityContext": {"allowPrivilegeEscalation": null, "capabilities": {"drop": null}}}],
    }));
    let (status, answer) = send(&base, "POST", "/api/v1/namespaces/dev/pods", &nulls).await;
    assert_eq!(status, 200, "{answer}");
    let typed = pod(json!({
        "securityContext": {"runAsNonRoot": "no", "seccompProfile": {"type": null}},
        "containers": [{"name": "c", "image": "busybox", "securityContext": {"allowPrivilegeEscalation": "yes"}}],
    }));
    let (status, answer) = send(&base, "POST", "/api/v1/namespaces/dev/pods", &typed).await;
    assert_eq!(status, 200, "{answer}");
    for s in seen.lock().unwrap().iter() {
        let up: serde_json::Value = serde_json::from_str(&s.body).unwrap();
        assert_eq!(up["spec"]["securityContext"]["runAsNonRoot"], true, "{up}");
        assert_eq!(
            up["spec"]["securityContext"]["seccompProfile"]["type"], "RuntimeDefault",
            "{up}"
        );
        let sc = &up["spec"]["containers"][0]["securityContext"];
        assert_eq!(sc["allowPrivilegeEscalation"], false, "{up}");
        assert_eq!(sc["capabilities"]["drop"], json!(["ALL"]), "{up}");
    }
    seen.lock().unwrap().clear();

    // Ordinary writes pass: built-in kinds, a namespace with a label of its
    // own or the restricted standard, the default service account, a
    // container removed by name, kubectl apply's element order, eviction.
    for (method, path, content, body) in [
        ("POST", "/api/v1/namespaces/dev/configmaps", js, "{}".to_owned()),
        ("POST", "/api/v1/namespaces/dev/services", js, "{}".to_owned()),
        ("POST", "/api/v1/namespaces/dev/persistentvolumeclaims", js, "{}".to_owned()),
        ("DELETE", "/api/v1/namespaces/dev/pods/web", js, String::new()),
        ("POST", "/apis/autoscaling/v2/namespaces/dev/horizontalpodautoscalers", js, "{}".to_owned()),
        ("POST", "/apis/policy/v1/namespaces/dev/poddisruptionbudgets", js, "{}".to_owned()),
        ("POST", "/api/v1/namespaces/dev/pods/web/eviction", js, "{}".to_owned()),
        ("POST", "/api/v1/namespaces", js, json!({"metadata": {"name": "x", "labels": {"team": "a", "pod-security.kubernetes.io/enforce": "restricted", "pod-security.kubernetes.io/enforce-version": "latest"}}}).to_string()),
        ("PATCH", "/api/v1/namespaces/dev", merge, json!({"metadata": {"labels": {"team": "b"}}}).to_string()),
        ("PATCH", "/api/v1/namespaces/dev", "application/json-patch+json", json!([{"op": "add", "path": "/metadata/labels/team", "value": "b"}]).to_string()),
        ("POST", "/api/v1/namespaces/dev/pods", js, pod_sa("default")),
        ("PATCH", "/apis/apps/v1/namespaces/dev/deployments/d", smp, json!({"spec": {"template": {"spec": {"containers": [{"name": "old", "$patch": "delete"}]}}}}).to_string()),
        ("PATCH", "/apis/apps/v1/namespaces/dev/deployments/d", smp, json!({"spec": {"template": {"spec": {"$setElementOrder/containers": [{"name": "c"}], "containers": [{"name": "c", "image": "nginx"}]}}}}).to_string()),
    ] {
        let r = reqwest::Client::new()
            .request(method.parse().unwrap(), format!("{base}{path}"))
            .bearer_auth(PLACEHOLDER)
            .header("content-type", content)
            .body(body.clone())
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        assert_eq!(status, 200, "{method} {path} {body}: {}", r.text().await.unwrap());
    }
}

/// Port-forwarding into a pod on the node's network reaches the node's
/// own loopback (a kubelet, etcd): refused, after the proxy looks the pod
/// up. A pod on its own network still port-forwards
/// (`upgrades_are_bridged_for_port_forward`).
#[tokio::test]
async fn port_forward_into_a_pod_on_the_nodes_network_is_refused() {
    let pki = Pki::new();
    let (server, asked) = host_network_api(&pki).await;
    let (_p, base, _) = proxy(vec![grant(
        &pki,
        &server,
        Auth::Bearer(REAL.into()),
        Limits::default(),
    )])
    .await;
    let mut c = TcpStream::connect(base.trim_start_matches("http://"))
        .await
        .unwrap();
    let head = format!(
        "GET /api/v1/namespaces/kube-system/pods/etcd-n1/portforward?ports=2379 HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {PLACEHOLDER}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n"
    );
    c.write_all(head.as_bytes()).await.unwrap();
    let mut buf = vec![0u8; 4096];
    let n = c.read(&mut buf).await.unwrap();
    let resp = String::from_utf8_lossy(&buf[..n]).to_string();
    assert!(resp.starts_with("HTTP/1.1 403"), "{resp}");
    assert_eq!(
        *asked.lock().unwrap(),
        ["GET /api/v1/namespaces/kube-system/pods/etcd-n1"],
        "the proxy did not look the pod up, or forwarded anyway"
    );
}
