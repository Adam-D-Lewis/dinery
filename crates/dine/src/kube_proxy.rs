//! The Kubernetes API proxy dined runs for a sandbox granted clusters. The
//! sandbox's kubeconfig points here with a placeholder bearer token made
//! for that sandbox; the proxy finds the cluster by it, checks the request
//! against the credential's limits, and sends it on with the real token or
//! client certificate, which never enter the sandbox.
//!
//! A request is read the way the API server reads it (its RequestInfo):
//! verb, namespace, resource, subresource and name. With a namespace list,
//! every resource request must name one of them (a namespace object itself
//! counts as its own namespace); discovery and other read-only paths such
//! as `/version` and `/openapi` stay open, since kubectl needs them.
//! Read-only allows get, list and watch, and no port-forward or proxy,
//! which reach past the API. Impersonation headers are refused: the real
//! credential might be allowed to impersonate. Under any limits, exec and
//! attach are refused, and so are the API server's proxies to nodes,
//! services and pods, RBAC writes and PersistentVolume writes
//! (`reaches_the_node`), every write outside the built-in workloads
//! (`WRITABLE`), a namespace's Pod Security labels weaker than
//! "restricted" (`namespace_body`), and a port-forward to a pod on the
//! node's network (`port_forward_ok`). A workload an agent writes (any kind
//! with a pod template, created, replaced or patched) may use only
//! emptyDir, configMap, persistentVolumeClaim, ephemeral and downwardAPI
//! volumes, may not read a Secret or a service account token, runs as the
//! default service account, and must meet the "restricted" Pod Security
//! Standard; dine sets its safe settings wherever the agent left them out
//! or put something else there (`workload_body`).
//!
//! Revoking a grant (`Proxy::set` without it) refuses its placeholder from
//! then on and cuts its open watches, log streams and exec sessions.

use http_body_util::BodyExt;
use http_body_util::combinators::UnsyncBoxBody;
use hyper::body::{Body, Bytes, Frame, Incoming};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncWrite};

const CONNECT: Duration = Duration::from_secs(15);

/// How the proxy authenticates to the cluster.
#[derive(Clone, PartialEq, Eq)]
pub enum Auth {
    Bearer(String),
    ClientCert { cert_pem: String, key_pem: String },
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Auth::Bearer(_) => "Bearer(..)",
            Auth::ClientCert { .. } => "ClientCert(..)",
        })
    }
}

/// The cluster's API server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    /// `https://host[:port][/prefix]`.
    pub server: String,
    /// The CA that signs the server's certificate, PEM. `None`: the public
    /// web roots.
    pub ca: Option<String>,
    pub auth: Auth,
}

/// What a sandbox may do on the cluster, past what the credential allows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Limits {
    /// Empty: every namespace.
    pub namespaces: Vec<String>,
    pub read_only: bool,
}

/// One cluster granted to the sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// The credential's vault name.
    pub credential: String,
    /// The bearer token the sandbox's kubeconfig holds for it.
    pub placeholder: String,
    pub upstream: Upstream,
    pub limits: Limits,
}

/// One request a sandbox made, for its audit log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    pub credential: String,
    pub verb: String,
    pub namespace: Option<String>,
    pub resource: Option<String>,
    pub subresource: Option<String>,
    pub name: Option<String>,
    pub path: String,
    /// The cluster's answer, if it was asked.
    pub status: Option<u16>,
    /// Why the proxy refused it, if it did.
    pub refused: Option<String>,
    /// Unix seconds.
    pub at: u64,
}

/// A request as the API server reads it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Info {
    pub verb: String,
    pub namespace: Option<String>,
    /// `None` for discovery and other paths that are not resources.
    pub resource: Option<String>,
    pub subresource: Option<String>,
    pub name: Option<String>,
    pub group: Option<String>,
}

/// Reads method, path and query the way the API server's RequestInfo does.
pub fn classify(method: &Method, path: &str, query: Option<&str>) -> Result<Info, String> {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if path.contains('%')
        || !path.starts_with('/')
        || parts.iter().any(|p| *p == "." || *p == "..")
        || parts[..parts.len().saturating_sub(1)]
            .iter()
            .any(|p| p.is_empty())
    {
        return Err(format!("the path {path:?} is not one the proxy passes on"));
    }
    let watch_param = query.is_some_and(|q| {
        q.split('&')
            .any(|kv| kv == "watch=true" || kv == "watch=1" || kv == "watch")
    });
    let (group, rest) = match parts.as_slice() {
        ["api", _v, rest @ ..] => (Some(String::new()), rest),
        ["apis", g, _v, rest @ ..] => (Some((*g).to_owned()), rest),
        _ => (None, &[][..]),
    };
    let Some(group) = group else {
        return Ok(Info {
            verb: method.as_str().to_lowercase(),
            ..Info::default()
        });
    };
    let mut rest: Vec<&str> = rest.iter().copied().filter(|p| !p.is_empty()).collect();
    let mut watch = watch_param;
    if rest.first() == Some(&"watch") {
        watch = true;
        rest.remove(0);
    }
    let mut info = Info {
        group: Some(group),
        ..Info::default()
    };
    if rest.first() == Some(&"namespaces") && rest.len() >= 2 {
        info.namespace = Some(rest[1].to_owned());
        if rest.len() == 2 {
            info.resource = Some("namespaces".into());
            info.name = Some(rest[1].to_owned());
            rest.clear();
        } else {
            rest.drain(..2);
        }
    }
    if let Some(r) = rest.first() {
        info.resource = Some((*r).to_owned());
    }
    if let Some(n) = rest.get(1) {
        info.name = Some((*n).to_owned());
    }
    if let Some(s) = rest.get(2) {
        info.subresource = Some((*s).to_owned());
    }
    if rest.first() == Some(&"namespaces") && info.name.is_some() {
        info.namespace = info.name.clone();
    }
    let connect = matches!(
        info.subresource.as_deref(),
        Some("exec" | "attach" | "portforward")
    );
    info.verb = match *method {
        _ if info.resource.is_none() => method.as_str().to_lowercase(),
        Method::GET | Method::HEAD if connect => "create".into(),
        Method::GET | Method::HEAD if watch => "watch".into(),
        Method::GET | Method::HEAD if info.name.is_some() => "get".into(),
        Method::GET | Method::HEAD => "list".into(),
        Method::POST => "create".into(),
        Method::PUT => "update".into(),
        Method::PATCH => "patch".into(),
        Method::DELETE if info.name.is_some() => "delete".into(),
        Method::DELETE => "deletecollection".into(),
        _ => return Err(format!("{method} is not a Kubernetes API method")),
    };
    Ok(info)
}

/// Reviews of the caller's own rights: harmless, and `kubectl auth can-i`
/// needs them under any limit.
fn self_review(i: &Info) -> bool {
    i.verb == "create"
        && matches!(
            i.group.as_deref(),
            Some("authorization.k8s.io" | "authentication.k8s.io")
        )
        && matches!(
            i.resource.as_deref(),
            Some("selfsubjectaccessreviews" | "selfsubjectrulesreviews" | "selfsubjectreviews")
        )
}

/// Requests whose answer would carry a credential into the sandbox: a
/// Secret's data (every verb but create answers with the stored object),
/// a service account token (TokenRequest), a certificate request.
fn hands_back_credentials(i: &Info) -> Option<String> {
    let core = i.group.as_deref() == Some("");
    match (i.resource.as_deref(), i.subresource.as_deref()) {
        (Some("secrets"), None) if core && i.verb != "create" => Some(
            "reading or changing a Secret would bring its values into the sandbox; dine allows only creating Secrets"
                .into(),
        ),
        (Some("serviceaccounts"), Some("token")) if core => {
            Some("service account tokens are not handed to sandboxes".into())
        }
        (Some("certificatesigningrequests"), _)
            if i.group.as_deref() == Some("certificates.k8s.io") =>
        {
            Some("certificate requests are not allowed through dine".into())
        }
        _ => None,
    }
}

/// Requests that reach past a workload to the node or the cluster's
/// rights, under any limits: the API server's proxies (to a node's
/// kubelet, a service, a pod), RBAC writes, and PersistentVolumes (which
/// can be a directory on the node for a claim to mount).
fn reaches_the_node(i: &Info) -> Option<String> {
    let core = i.group.as_deref() == Some("");
    let reads = matches!(i.verb.as_str(), "get" | "list" | "watch");
    match (i.resource.as_deref(), i.subresource.as_deref()) {
        (Some("nodes" | "services" | "pods"), Some("proxy")) | (Some("proxy"), _) if core => {
            Some("the API server's proxy reaches past the API, to a node or into a pod".into())
        }
        (Some("persistentvolumes"), _) if core && !reads && i.verb != "delete" => {
            Some("a PersistentVolume can be a directory on the node".into())
        }
        (Some(r), _) if i.group.as_deref() == Some("rbac.authorization.k8s.io") && !reads => Some(
            format!("changing {r} would give lasting rights on the cluster"),
        ),
        _ => None,
    }
}

/// The kinds an agent may write (create, change or delete), by API group:
/// the built-in workloads and what they use. Anything else is refused under
/// any limits, as a delete too: admission webhooks and policies (a webhook
/// to an outside address rewrites every new pod after dine's check and is
/// sent its Secrets), aggregated APIs, CRDs and every custom resource (a
/// controller such as Argo Workflows or Tekton runs pods dine never sees),
/// controller revisions (a rollback's pod template), nodes, service
/// accounts (an annotation gives one cloud credentials), endpoints (the API
/// server's own address), bindings, priority and runtime classes, leases.
const WRITABLE: &[(&str, &[&str])] = &[
    (
        "",
        &[
            "pods",
            "services",
            "configmaps",
            "secrets",
            "persistentvolumeclaims",
            "replicationcontrollers",
            "podtemplates",
            "namespaces",
            "events",
        ],
    ),
    (
        "apps",
        &["deployments", "statefulsets", "daemonsets", "replicasets"],
    ),
    ("batch", &["jobs", "cronjobs"]),
    ("autoscaling", &["horizontalpodautoscalers"]),
    ("policy", &["poddisruptionbudgets"]),
];

/// Why write `i` is off `WRITABLE`, if it is. Of subresources only scaling,
/// evicting a pod and port-forwarding to one are writes: never a status, a
/// binding to a node, a token or an approval.
fn off_the_list(i: &Info) -> Option<String> {
    if matches!(i.verb.as_str(), "get" | "list" | "watch") {
        return None;
    }
    let r = i.resource.as_deref()?;
    let group = i.group.as_deref().unwrap_or_default();
    let kind_ok = WRITABLE
        .iter()
        .any(|(g, kinds)| *g == group && kinds.contains(&r));
    let sub_ok = match i.subresource.as_deref() {
        None | Some("scale") => true,
        Some("eviction" | "portforward") => r == "pods",
        Some(_) => false,
    };
    if kind_ok && sub_ok {
        return None;
    }
    let what = match (group, i.subresource.as_deref()) {
        ("", None) => r.to_owned(),
        ("", Some(s)) => format!("{r}/{s}"),
        (g, None) => format!("{r}.{g}"),
        (g, Some(s)) => format!("{r}.{g}/{s}"),
    };
    Some(format!(
        "{} on {what} is not one of the writes dine lets through: only built-in workloads and what they use; \
         a webhook, a custom resource's controller, a node or a service account could run or reach what dine never checked",
        i.verb
    ))
}

/// Resources whose objects hold a pod spec.
fn holds_pods(i: &Info) -> bool {
    matches!(
        (i.group.as_deref(), i.resource.as_deref()),
        (
            Some(""),
            Some("pods" | "replicationcontrollers" | "podtemplates")
        ) | (
            Some("apps"),
            Some("deployments" | "statefulsets" | "daemonsets" | "replicasets")
        ) | (Some("batch"), Some("jobs" | "cronjobs"))
    )
}

/// Whether request `i`'s body must be read first: it writes a pod spec.
pub fn writes_pods(i: &Info) -> bool {
    holds_pods(i)
        && i.subresource.is_none()
        && matches!(i.verb.as_str(), "create" | "update" | "patch")
}

/// Whether request `i` writes a namespace object (its labels).
fn writes_namespace(i: &Info) -> bool {
    i.group.as_deref() == Some("")
        && i.resource.as_deref() == Some("namespaces")
        && i.subresource.is_none()
        && matches!(i.verb.as_str(), "create" | "update" | "patch")
}

/// Whether request `i`'s body must be read and checked (`checked_body`)
/// before it goes on.
pub fn checks_body(i: &Info) -> bool {
    writes_pods(i) || writes_namespace(i)
}

/// The body of request `i` (`checks_body`) as it goes on, or why not.
pub fn checked_body(i: &Info, content_type: &str, body: &[u8]) -> Result<Vec<u8>, String> {
    match writes_namespace(i) {
        true => namespace_body(content_type, body).map(|()| body.to_vec()),
        false => workload_body(i, content_type, body),
    }
}

/// The Pod Security Admission labels on a namespace.
const POD_SECURITY: &str = "pod-security.kubernetes.io/";

/// Whether Pod Security label `key` may be set to `v`: the "restricted"
/// level, or any version.
fn pod_security_ok(key: &str, v: &serde_json::Value) -> bool {
    match key.ends_with("-version") {
        true => v.is_string(),
        false => v.as_str() == Some("restricted"),
    }
}

/// Why a namespace body (create or patch) would relax the Pod Security
/// Admission labels, if it would: a level other than "restricted", a label
/// removed, the labels replaced, or a strategic merge directive.
fn namespace_body(content_type: &str, body: &[u8]) -> Result<(), String> {
    let refused = |why: &str| {
        Err(format!(
            "{why} could relax the namespace's Pod Security labels; dine allows only the \"restricted\" level there"
        ))
    };
    if content_type.starts_with("application/json-patch+json") {
        let ops: Vec<serde_json::Value> = serde_json::from_slice(body)
            .map_err(|_| "dine reads JSON patches only as JSON".to_string())?;
        for op in &ops {
            if op["op"].as_str() == Some("test") {
                continue;
            }
            for p in [op["path"].as_str(), op["from"].as_str()]
                .into_iter()
                .flatten()
            {
                let p = p.replace("~1", "/").replace("~0", "~");
                let ok = match p.strip_prefix("/metadata/labels/") {
                    Some(key) if key.starts_with(POD_SECURITY) => {
                        matches!(op["op"].as_str(), Some("add" | "replace"))
                            && op["from"].is_null()
                            && pod_security_ok(key, &op["value"])
                    }
                    Some(_) => true,
                    None => !matches!(p.as_str(), "" | "/metadata" | "/metadata/labels"),
                };
                if !ok {
                    return refused(&format!("a JSON patch to {p}"));
                }
            }
        }
        return Ok(());
    }
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|_| {
        "dine reads namespaces only as JSON: send this one as JSON (kubectl does)".to_string()
    })?;
    fn directive(v: &serde_json::Value) -> bool {
        match v {
            serde_json::Value::Object(m) => {
                m.keys().any(|k| k.starts_with('$')) || m.values().any(directive)
            }
            serde_json::Value::Array(a) => a.iter().any(directive),
            _ => false,
        }
    }
    if directive(&v) {
        return refused("a patch directive");
    }
    match v.pointer("/metadata/labels") {
        None => Ok(()),
        Some(serde_json::Value::Object(labels)) => {
            match labels
                .iter()
                .find(|(k, v)| k.starts_with(POD_SECURITY) && !pod_security_ok(k, v))
            {
                Some((k, v)) => refused(&format!("{k}: {v}")),
                None => Ok(()),
            }
        }
        Some(_) => refused("labels that are not an object"),
    }
}

/// Volume types a workload may use: none reaches the node, a Secret or a
/// token. Anything else (hostPath, nfs, a CSI driver, a Secret, a
/// projected token) is refused.
const VOLUMES: &[&str] = &[
    "emptyDir",
    "configMap",
    "persistentVolumeClaim",
    "ephemeral",
    "downwardAPI",
];

/// Where request `i`'s body holds its pod spec, as a JSON pointer.
fn pod_spec_at(i: &Info) -> &'static str {
    match i.resource.as_deref() {
        Some("pods") => "/spec",
        Some("podtemplates") => "/template/spec",
        Some("cronjobs") => "/spec/jobTemplate/spec/template/spec",
        _ => "/spec/template/spec",
    }
}

/// Why a `securityContext` (a pod's or a container's) breaks Kubernetes'
/// "restricted" Pod Security Standard, if it does.
fn security_context_problem(sc: &serde_json::Value) -> Option<String> {
    let bad = |pointer: &str, value: serde_json::Value| sc.pointer(pointer) == Some(&value);
    let unconfined = |pointer: &str| {
        sc.pointer(pointer)
            .and_then(|v| v.as_str())
            .is_some_and(|t| t.eq_ignore_ascii_case("Unconfined"))
    };
    if bad("/privileged", true.into()) {
        return Some("a privileged container".into());
    }
    if bad("/allowPrivilegeEscalation", true.into()) {
        return Some("a container allowed to escalate its privileges".into());
    }
    if bad("/runAsNonRoot", false.into()) || bad("/runAsUser", 0.into()) {
        return Some("a container running as root".into());
    }
    if unconfined("/seccompProfile/type") || unconfined("/appArmorProfile/type") {
        return Some("a container without its seccomp or AppArmor profile".into());
    }
    if sc
        .pointer("/procMount")
        .is_some_and(|v| v.as_str() != Some("Default"))
    {
        return Some("a container with /proc unmasked".into());
    }
    if bad("/windowsOptions/hostProcess", true.into()) {
        return Some("a Windows host process".into());
    }
    let added = sc
        .pointer("/capabilities/add")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if let Some(cap) = added
        .iter()
        .find(|c| c.as_str() != Some("NET_BIND_SERVICE"))
    {
        return Some(format!("a container adding capability {cap}"));
    }
    if let Some(se) = sc.get("seLinuxOptions") {
        let ok_type = se.get("type").and_then(|t| t.as_str()).is_none_or(|t| {
            matches!(
                t,
                "" | "container_t" | "container_init_t" | "container_kvm_t"
            )
        });
        if !ok_type || se.get("user").is_some() || se.get("role").is_some() {
            return Some("a container with its own SELinux options".into());
        }
    }
    if sc
        .get("sysctls")
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty())
    {
        return Some("a pod setting sysctls".into());
    }
    None
}

/// Why pod spec `spec` would reach the node, a Secret or a token, if it
/// would: a volume not in `VOLUMES`, a host namespace or port, or a pod or
/// container that breaks the "restricted" Pod Security Standard.
fn pod_spec_problem(spec: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    let arr = |v: Option<&serde_json::Value>| -> Vec<serde_json::Value> {
        v.and_then(|v| v.as_array()).cloned().unwrap_or_default()
    };
    for v in arr(spec.get("volumes")) {
        let kinds: Vec<&String> = v
            .as_object()
            .map(|m| {
                m.keys()
                    .filter(|k| *k != "name" && !k.starts_with('$'))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(k) = kinds.iter().find(|k| !VOLUMES.contains(&k.as_str())) {
            return Some(format!("a pod mounting a {k} volume"));
        }
    }
    for k in ["hostNetwork", "hostPID", "hostIPC"] {
        if spec.get(k) == Some(&serde_json::Value::Bool(true)) {
            return Some(format!("a pod sharing the node's namespaces ({k})"));
        }
    }
    if let Some(why) = spec
        .get("securityContext")
        .and_then(security_context_problem)
    {
        return Some(why);
    }
    for key in ["containers", "initContainers", "ephemeralContainers"] {
        for c in arr(spec.get(key)) {
            if arr(c.get("env"))
                .iter()
                .any(|e| e.pointer("/valueFrom/secretKeyRef").is_some())
                || arr(c.get("envFrom"))
                    .iter()
                    .any(|e| e.get("secretRef").is_some())
            {
                return Some("a container reading a Secret into its environment".into());
            }
            if arr(c.get("ports"))
                .iter()
                .any(|p| p.get("hostPort").and_then(|h| h.as_u64()).unwrap_or(0) != 0)
            {
                return Some("a container on a port of the node (hostPort)".into());
            }
            if let Some(why) = c.get("securityContext").and_then(security_context_problem) {
                return Some(why);
            }
        }
    }
    if spec.get("automountServiceAccountToken") == Some(&serde_json::Value::Bool(true)) {
        return Some("a pod mounting its service account's token".into());
    }
    // On EKS (IRSA, Pod Identity), GKE and AKS a service account can be
    // tied to a cloud identity, whose credentials any pod running as it
    // gets, token mounted or not. Only the namespace's default one.
    for key in ["serviceAccountName", "serviceAccount"] {
        match spec.get(key) {
            None | Some(serde_json::Value::Null) => {}
            Some(v) if matches!(v.as_str(), Some("" | "default")) => {}
            Some(v) => return Some(format!("a pod running as service account {v}")),
        }
    }
    patch_directive_problem(&serde_json::Value::Object(spec.clone()), false)
}

/// Strategic merge patch directives in a pod spec that could strip the
/// safe settings dine fills in. Only two are harmless: `$setElementOrder`
/// (kubectl apply's list order) and `$patch: delete` on an item of a list,
/// named by its key, which removes that item (a container, a volume)
/// whole. `$patch` on a map (`securityContext`), `$patch: replace`,
/// `$retainKeys`, `$deleteFromPrimitiveList` and any other are refused.
fn patch_directive_problem(v: &serde_json::Value, list_item: bool) -> Option<String> {
    match v {
        serde_json::Value::Object(m) => {
            let named = m.keys().any(|k| !k.starts_with('$'));
            let harmful = m.iter().any(|(k, val)| match k.as_str() {
                k if k.starts_with("$setElementOrder/") => false,
                "$patch" => !(val == "merge" || (val == "delete" && list_item && named)),
                k => k.starts_with('$'),
            });
            if harmful {
                return Some("a patch directive removing a pod's settings".into());
            }
            m.values().find_map(|v| patch_directive_problem(v, false))
        }
        serde_json::Value::Array(a) => a.iter().find_map(|v| patch_directive_problem(v, true)),
        _ => None,
    }
}

/// Why a pod's annotations turn off its AppArmor or seccomp profile, if
/// they do.
fn annotations_problem(meta: Option<&serde_json::Value>) -> Option<String> {
    let notes = meta?.get("annotations")?.as_object()?;
    notes
        .iter()
        .any(|(k, v)| {
            (k.contains("apparmor.security.beta.kubernetes.io")
                || k.contains("seccomp.security.alpha.kubernetes.io"))
                && v.as_str()
                    .is_some_and(|v| v.to_ascii_lowercase().contains("unconfined"))
        })
        .then(|| "a pod without its AppArmor or seccomp profile".into())
}

/// Member `key` of object `v`, made an empty object if it is missing or
/// not an object (a patch's `null`, which would remove it).
fn object_at<'a>(
    v: &'a mut serde_json::Value,
    key: &str,
) -> &'a mut serde_json::Map<String, serde_json::Value> {
    let m = v.as_object_mut().expect("an object");
    let slot = m
        .entry(key)
        .or_insert_with(|| serde_json::Value::Object(Default::default()));
    if !slot.is_object() {
        *slot = serde_json::Value::Object(Default::default());
    }
    slot.as_object_mut().expect("an object")
}

/// Fills in what the "restricted" standard asks where `spec` leaves it
/// out: no service account token, a non-root user, the runtime's default
/// seccomp profile, and in every container no privilege escalation and
/// every capability dropped.
fn fix_pod_spec(spec: &mut serde_json::Value) {
    let m = spec.as_object_mut().expect("an object");
    m.insert(
        "automountServiceAccountToken".into(),
        serde_json::Value::Bool(false),
    );
    // Whatever stands in a safe setting's place that is not a safe value
    // (left out, a patch's `null`, the wrong type) is replaced with one.
    let sc = object_at(spec, "securityContext");
    sc.insert("runAsNonRoot".into(), serde_json::Value::Bool(true));
    let seccomp_ok = sc
        .get("seccompProfile")
        .and_then(|p| p.get("type"))
        .and_then(|t| t.as_str())
        .is_some_and(|t| matches!(t, "RuntimeDefault" | "Localhost"));
    if !seccomp_ok {
        sc.insert(
            "seccompProfile".into(),
            serde_json::json!({"type": "RuntimeDefault"}),
        );
    }
    for key in ["containers", "initContainers", "ephemeralContainers"] {
        let Some(list) = spec.get_mut(key).and_then(|v| v.as_array_mut()) else {
            continue;
        };
        for c in list.iter_mut().filter(|c| c.is_object()) {
            if c.get("$patch").is_some() {
                continue;
            }
            let sc = object_at(c, "securityContext");
            sc.insert(
                "allowPrivilegeEscalation".into(),
                serde_json::Value::Bool(false),
            );
            let caps = sc
                .entry("capabilities")
                .or_insert_with(|| serde_json::json!({}));
            if !caps.is_object() {
                *caps = serde_json::json!({});
            }
            let drop = caps
                .as_object_mut()
                .expect("an object")
                .entry("drop")
                .or_insert_with(|| serde_json::json!([]));
            if !drop.is_array() {
                *drop = serde_json::json!([]);
            }
            let drop = drop.as_array_mut().expect("an array");
            if !drop.iter().any(|d| d.as_str() == Some("ALL")) {
                drop.push("ALL".into());
            }
        }
    }
}

/// A body writing a pod spec (`writes_pods`) of request `i`, as it goes
/// on: refused when the pod would reach the node, a Secret or a service
/// account token (`pod_spec_problem`), else with the safe settings filled
/// in (`fix_pod_spec`). A JSON patch may not touch the pod spec at all.
pub fn workload_body(i: &Info, content_type: &str, body: &[u8]) -> Result<Vec<u8>, String> {
    let refused = |why: String| {
        format!(
            "{why} would reach the node or bring a credential within the agent's reach; dine does not allow it"
        )
    };
    let at = pod_spec_at(i);
    if content_type.starts_with("application/json-patch+json") {
        let ops: Vec<serde_json::Value> = serde_json::from_slice(body)
            .map_err(|_| "dine reads JSON patches only as JSON".to_string())?;
        // One path holds the other: the op writes into the pod spec, or
        // replaces something holding it.
        let overlaps = |p: &str| {
            let p = p.replace("~1", "/").replace("~0", "~");
            p == at
                || p.is_empty()
                || at.starts_with(&format!("{p}/"))
                || p.starts_with(&format!("{at}/"))
        };
        for op in &ops {
            let path = op["path"].as_str().unwrap_or("");
            let from = op["from"].as_str();
            if overlaps(path) || from.is_some_and(overlaps) {
                return Err(refused(format!("a JSON patch to {path}")));
            }
            if op["value"]
                .to_string()
                .to_ascii_lowercase()
                .contains("unconfined")
            {
                return Err(refused(format!("a JSON patch to {path}")));
            }
        }
        return Ok(body.to_vec());
    }
    let mut v: serde_json::Value = serde_json::from_slice(body).map_err(|_| {
        "dine reads workloads only as JSON: send this one as JSON (kubectl does)".to_string()
    })?;
    let meta_at = at.strip_suffix("/spec").map(|m| format!("{m}/metadata"));
    if let Some(why) = annotations_problem(meta_at.as_deref().and_then(|m| v.pointer(m))) {
        return Err(refused(why));
    }
    if let Some(spec) = v.pointer_mut(at) {
        if spec.is_null() {
            *spec = serde_json::Value::Object(Default::default());
        }
        let Some(m) = spec.as_object() else {
            return Err(refused("a pod spec that is not an object".into()));
        };
        if let Some(why) = pod_spec_problem(m) {
            return Err(refused(why));
        }
        fix_pod_spec(spec);
    }
    serde_json::to_vec(&v).map_err(|e| e.to_string())
}

/// Whether `limits` allow request `i`, and why not.
pub fn allowed(limits: &Limits, i: &Info) -> Result<(), String> {
    if self_review(i) {
        return Ok(());
    }
    if let Some(why) = hands_back_credentials(i) {
        return Err(why);
    }
    if let Some(why) = reaches_the_node(i) {
        return Err(format!("{why}; dine does not allow it"));
    }
    // A command run in a pod reads what the pod holds: its service
    // account's token, its mounted Secrets.
    if i.group.as_deref() == Some("")
        && i.resource.as_deref() == Some("pods")
        && matches!(
            i.subresource.as_deref(),
            Some("exec" | "attach" | "ephemeralcontainers")
        )
    {
        return Err(format!(
            "{} in a pod would bring its service account token or Secrets within the agent's reach; dine does not allow it",
            i.subresource.as_deref().unwrap_or_default()
        ));
    }
    if let Some(why) = off_the_list(i) {
        return Err(why);
    }
    if writes_namespace(i) && i.verb == "update" {
        return Err(
            "replacing a namespace could drop its Pod Security labels; patch it instead".into(),
        );
    }
    let reads = matches!(i.verb.as_str(), "get" | "list" | "watch" | "head");
    if i.resource.is_none() {
        // Discovery, /version, /openapi, /healthz: read-only paths.
        return if reads || (!limits.read_only && limits.namespaces.is_empty()) {
            Ok(())
        } else {
            Err(format!("{} on this path is not allowed", i.verb))
        };
    }
    if limits.read_only {
        if !reads {
            return Err(format!(
                "this cluster is read-only for this agent: {} is not allowed",
                i.verb
            ));
        }
        if matches!(
            i.subresource.as_deref(),
            Some("exec" | "attach" | "portforward" | "proxy")
        ) {
            return Err(format!(
                "this cluster is read-only for this agent: {} is not allowed",
                i.subresource.as_deref().unwrap_or_default()
            ));
        }
    }
    if !limits.namespaces.is_empty() {
        match &i.namespace {
            Some(ns) if limits.namespaces.iter().any(|n| n == ns) => {}
            Some(ns) => {
                return Err(format!(
                    "namespace {ns} is not one this agent may use (allowed: {})",
                    limits.namespaces.join(", ")
                ));
            }
            None => {
                return Err(format!(
                    "this agent may use only namespace{} {}: cluster-wide requests are not allowed",
                    if limits.namespaces.len() == 1 {
                        ""
                    } else {
                        "s"
                    },
                    limits.namespaces.join(", ")
                ));
            }
        }
    }
    Ok(())
}

type Out = UnsyncBoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;
type Log = Box<dyn Fn(Use) + Send + Sync>;

struct Live {
    grant: Grant,
    tls: Result<Arc<rustls::ClientConfig>, String>,
    /// Shared with the grant's next token, which keeps its streams.
    cut: Arc<tokio::sync::watch::Sender<bool>>,
}

impl Live {
    fn cut(&self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let mut rx = self.cut.subscribe();
        Box::pin(async move {
            let _ = rx.wait_for(|c| *c).await;
        })
    }
}

/// One sandbox's proxy: the clusters it holds now, and its audit log.
pub struct Proxy {
    grants: Mutex<Vec<Arc<Live>>>,
    log: Log,
}

impl Proxy {
    pub fn new(log: Log) -> Proxy {
        Proxy {
            grants: Mutex::default(),
            log,
        }
    }

    /// The clusters the sandbox holds from now on. One that is gone, or
    /// changed, is cut: its open streams end.
    pub fn set(&self, grants: Vec<Grant>) {
        let mut held = self.grants.lock().unwrap();
        let mut next = Vec::new();
        // Only the login changed (a managed cluster's next token): the
        // same cluster, so its open streams go on.
        let same_but_login = |a: &Grant, b: &Grant| {
            a.credential == b.credential
                && a.placeholder == b.placeholder
                && a.limits == b.limits
                && a.upstream.server == b.upstream.server
                && a.upstream.ca == b.upstream.ca
        };
        for g in grants {
            if let Some(i) = held.iter().position(|l| l.grant == g) {
                next.push(held.remove(i));
                continue;
            }
            let cut = match held.iter().position(|l| same_but_login(&l.grant, &g)) {
                Some(i) => held.remove(i).cut.clone(),
                None => Arc::new(tokio::sync::watch::channel(false).0),
            };
            next.push(Arc::new(Live {
                tls: tls_config(&g.upstream),
                grant: g,
                cut,
            }));
        }
        for gone in held.drain(..) {
            let _ = gone.cut.send(true);
        }
        *held = next;
    }

    fn find(&self, token: &str) -> Option<Arc<Live>> {
        self.grants
            .lock()
            .unwrap()
            .iter()
            .find(|l| bool::from(l.grant.placeholder.as_bytes().ct_eq(token.as_bytes())))
            .cloned()
    }

    /// Serves one connection from the sandbox until it closes.
    pub async fn serve<IO>(self: &Arc<Self>, io: IO)
    where
        IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let me = self.clone();
        let svc = hyper::service::service_fn(move |req| {
            let me = me.clone();
            async move { Ok::<_, std::convert::Infallible>(me.answer(req).await) }
        });
        crate::http_conn::serve(io, svc, true).await;
    }

    async fn answer(&self, req: Request<Incoming>) -> Response<Out> {
        let token = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or_default();
        let Some(live) = self.find(token.trim()) else {
            return status(
                StatusCode::UNAUTHORIZED,
                "Unauthorized",
                "this token is not one dine gave this sandbox",
            );
        };
        let path = req.uri().path().to_owned();
        let query = req.uri().query().map(str::to_owned);
        let full_path = match &query {
            Some(q) => format!("{path}?{q}"),
            None => path.clone(),
        };
        let mut used = Use {
            credential: live.grant.credential.clone(),
            verb: req.method().as_str().to_lowercase(),
            namespace: None,
            resource: None,
            subresource: None,
            name: None,
            path: full_path.clone(),
            status: None,
            refused: None,
            at: now(),
        };
        let checked = classify(req.method(), &path, query.as_deref()).and_then(|i| {
            used.verb.clone_from(&i.verb);
            used.namespace.clone_from(&i.namespace);
            used.resource.clone_from(&i.resource);
            used.subresource.clone_from(&i.subresource);
            used.name.clone_from(&i.name);
            if req
                .headers()
                .keys()
                .any(|k| k.as_str().starts_with("impersonate-"))
            {
                return Err("impersonation is not allowed through dine".into());
            }
            allowed(&live.grant.limits, &i)
        });
        let info = match checked {
            Ok(()) => classify(req.method(), &path, query.as_deref()).ok(),
            Err(why) => {
                used.refused = Some(why.clone());
                (self.log)(used);
                return status(StatusCode::FORBIDDEN, "Forbidden", &why);
            }
        };
        if let Some(i) = info.as_ref().filter(|i| forwards_a_port(i))
            && let Err(why) = port_forward_ok(&live, i).await
        {
            used.refused = Some(why.clone());
            (self.log)(used);
            return status(StatusCode::FORBIDDEN, "Forbidden", &why);
        }
        let (mut parts, body) = req.into_parts();
        let body: Out = match info.as_ref().is_some_and(checks_body) {
            false => body
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
                .boxed_unsync(),
            true => {
                let read = http_body_util::Limited::new(body, MAX_WORKLOAD)
                    .collect()
                    .await;
                let checked = match read {
                    Ok(b) => {
                        let ct = parts
                            .headers
                            .get(header::CONTENT_TYPE)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("application/json")
                            .to_ascii_lowercase();
                        match info.as_ref() {
                            Some(i) => checked_body(i, &ct, &b.to_bytes()),
                            None => Err("dine could not read this request".into()),
                        }
                    }
                    Err(_) => Err(format!(
                        "dine reads at most {MAX_WORKLOAD} bytes of a workload"
                    )),
                };
                match checked {
                    Ok(b) => {
                        parts.headers.remove(header::CONTENT_LENGTH);
                        http_body_util::Full::new(Bytes::from(b))
                            .map_err(|e| match e {})
                            .boxed_unsync()
                    }
                    Err(why) => {
                        used.refused = Some(why.clone());
                        (self.log)(used);
                        return status(StatusCode::FORBIDDEN, "Forbidden", &why);
                    }
                }
            }
        };
        let req = Request::from_parts(parts, body);
        let resp = match forward(&live, req, &full_path).await {
            Ok(r) => r,
            Err(e) => status(
                StatusCode::BAD_GATEWAY,
                "ServiceUnavailable",
                &format!("dine could not reach the cluster: {e}"),
            ),
        };
        used.status = Some(resp.status().as_u16());
        (self.log)(used);
        resp
    }
}

/// Whether request `i` port-forwards to a pod.
fn forwards_a_port(i: &Info) -> bool {
    i.group.as_deref() == Some("")
        && i.resource.as_deref() == Some("pods")
        && i.subresource.as_deref() == Some("portforward")
}

/// Refuses a port-forward to a pod on the node's network (`hostNetwork`,
/// as kube-system's static pods are): it would reach the node's own
/// loopback (the kubelet, etcd). The pod is looked up first, with the
/// grant's credential; one that cannot be read is refused.
async fn port_forward_ok(live: &Live, i: &Info) -> Result<(), String> {
    let (Some(ns), Some(name)) = (&i.namespace, &i.name) else {
        return Err("a port-forward names its pod's namespace and name".into());
    };
    let path = format!("/api/v1/namespaces/{ns}/pods/{name}");
    let req = Request::builder()
        .method(Method::GET)
        .uri(&path)
        .header(header::ACCEPT, "application/json")
        .body(
            http_body_util::Empty::new()
                .map_err(|e| match e {})
                .boxed_unsync(),
        )
        .map_err(|e| e.to_string())?;
    let unread = |e: String| format!("dine could not read pod {name} to check its network: {e}");
    let resp = forward(live, req, &path).await.map_err(unread)?;
    if resp.status() != StatusCode::OK {
        return Err(unread(format!("the cluster answered {}", resp.status())));
    }
    let mut answer = resp.into_body();
    let mut body = Vec::new();
    while let Some(frame) = answer.frame().await {
        let frame = frame.map_err(|e| unread(e.to_string()))?;
        if let Ok(d) = frame.into_data() {
            body.extend_from_slice(&d);
        }
        if body.len() > MAX_WORKLOAD {
            return Err(unread("the answer is too large".into()));
        }
    }
    let pod: serde_json::Value =
        serde_json::from_slice(&body).map_err(|_| unread("the answer is not JSON".into()))?;
    match pod.pointer("/spec/hostNetwork") {
        Some(serde_json::Value::Bool(true)) => Err(format!(
            "pod {name} is on the node's network: port-forwarding to it would reach the node itself; dine does not allow it"
        )),
        _ => Ok(()),
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A Kubernetes `Status` answer, which kubectl prints as its message.
/// What a sandbox's call gets while its clusters cannot be served:
/// a Status kubectl prints.
pub fn unavailable(message: &str) -> Response<Out> {
    status(
        StatusCode::SERVICE_UNAVAILABLE,
        "ServiceUnavailable",
        message,
    )
}

fn status(code: StatusCode, reason: &str, message: &str) -> Response<Out> {
    let body = serde_json::json!({
        "kind": "Status",
        "apiVersion": "v1",
        "metadata": {},
        "status": "Failure",
        "message": message,
        "reason": reason,
        "code": code.as_u16(),
    });
    Response::builder()
        .status(code)
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            http_body_util::Full::new(Bytes::from(body.to_string()))
                .map_err(|e| match e {})
                .boxed_unsync(),
        )
        .expect("a valid response")
}

fn tls_config(u: &Upstream) -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    match &u.ca {
        Some(pem) => {
            for c in CertificateDer::pem_slice_iter(pem.as_bytes()) {
                let c = c.map_err(|e| format!("the cluster's CA is not PEM: {e}"))?;
                roots
                    .add(c)
                    .map_err(|e| format!("the cluster's CA is not a certificate: {e}"))?;
            }
        }
        None => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
    }
    let b = rustls::ClientConfig::builder_with_provider(dine_tls::provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots);
    let mut cfg = match &u.auth {
        Auth::Bearer(_) => b.with_no_client_auth(),
        Auth::ClientCert { cert_pem, key_pem } => {
            let certs = CertificateDer::pem_slice_iter(cert_pem.as_bytes())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("the client certificate is not PEM: {e}"))?;
            let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
                .map_err(|e| format!("the client key is not PEM: {e}"))?;
            b.with_client_auth_cert(certs, key)
                .map_err(|e| format!("the client certificate does not fit its key: {e}"))?
        }
    };
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

/// Headers that never go upstream: the sandbox's token, who to act as,
/// what a front proxy would vouch for, and this hop's own.
fn dropped(name: &HeaderName, upgrade: bool) -> bool {
    let n = name.as_str();
    n == "authorization"
        || n == "host"
        || n.starts_with("impersonate-")
        || n.starts_with("x-remote-")
        || n.starts_with("proxy-")
        || matches!(n, "keep-alive" | "te" | "trailer" | "transfer-encoding")
        || (!upgrade && matches!(n, "connection" | "upgrade"))
}

/// The most of a workload's body dine reads to check it.
const MAX_WORKLOAD: usize = 4 << 20;

async fn forward(live: &Live, mut req: Request<Out>, path: &str) -> Result<Response<Out>, String> {
    let tls = live.tls.clone()?;
    let base: Uri = live
        .grant
        .upstream
        .server
        .parse()
        .map_err(|e| format!("the server address is not valid: {e}"))?;
    if base.scheme_str() != Some("https") {
        return Err("the cluster's server must be an https:// address".into());
    }
    let host = base
        .host()
        .ok_or("the server address has no host")?
        .to_owned();
    let port = base.port_u16().unwrap_or(443);
    let prefix = base.path().trim_end_matches('/');
    let uri: Uri = format!("{prefix}{path}")
        .parse()
        .map_err(|e| format!("{e}"))?;
    let upgrade = req.headers().contains_key(header::UPGRADE);
    let mut headers = HeaderMap::new();
    for (k, v) in req.headers() {
        if !dropped(k, upgrade) {
            headers.append(k.clone(), v.clone());
        }
    }
    let authority = match base.port_u16() {
        Some(p) => format!("{host}:{p}"),
        None => host.clone(),
    };
    headers.insert(
        header::HOST,
        HeaderValue::from_str(&authority).map_err(|e| e.to_string())?,
    );
    if let Auth::Bearer(t) = &live.grant.upstream.auth {
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {t}"))
                .map_err(|_| "the cluster token is not a valid header value")?,
        );
    }
    let down_upgrade = upgrade.then(|| hyper::upgrade::on(&mut req));
    let (parts, body) = req.into_parts();
    let mut up = Request::builder().method(parts.method).uri(uri);
    *up.headers_mut().expect("builder") = headers;
    let up = up.body(body).map_err(|e| e.to_string())?;

    let tcp = tokio::time::timeout(
        CONNECT,
        tokio::net::TcpStream::connect((host.trim_matches(['[', ']']), port)),
    )
    .await
    .map_err(|_| "connecting timed out".to_string())?
    .map_err(|e| e.to_string())?;
    let name = ServerName::try_from(host.trim_matches(['[', ']']).to_owned())
        .map_err(|e| format!("{e}"))?;
    let stream = tokio::time::timeout(
        CONNECT,
        tokio_rustls::TlsConnector::from(tls).connect(name, tcp),
    )
    .await
    .map_err(|_| "the TLS handshake timed out".to_string())?
    .map_err(|e| format!("TLS: {e}"))?;
    let (mut send, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| e.to_string())?;
    let cut = live.cut();
    tokio::spawn(async move {
        tokio::select! {
            _ = conn.with_upgrades() => {}
            _ = cut => {}
        }
    });
    let mut resp = send.send_request(up).await.map_err(|e| e.to_string())?;

    if resp.status() == StatusCode::SWITCHING_PROTOCOLS {
        let Some(down) = down_upgrade else {
            return Err("the cluster switched protocols unasked".into());
        };
        let upstream = hyper::upgrade::on(&mut resp);
        let cut = live.cut();
        tokio::spawn(async move {
            let (Ok(down), Ok(upstream)) = (down.await, upstream.await) else {
                return;
            };
            let (mut a, mut b) = (TokioIo::new(down), TokioIo::new(upstream));
            tokio::select! {
                _ = tokio::io::copy_bidirectional(&mut a, &mut b) => {}
                _ = cut => {}
            }
        });
        let (parts, _) = resp.into_parts();
        return Ok(Response::from_parts(
            parts,
            http_body_util::Empty::new()
                .map_err(|e| match e {})
                .boxed_unsync(),
        ));
    }
    let (mut parts, body) = resp.into_parts();
    for n in ["keep-alive", "transfer-encoding", "connection"] {
        parts.headers.remove(n);
    }
    Ok(Response::from_parts(
        parts,
        Cut {
            inner: body,
            cut: live.cut(),
        }
        .boxed_unsync(),
    ))
}

/// A response body that ends with an error when its grant is revoked, so
/// the sandbox's connection closes mid-stream.
struct Cut {
    inner: Incoming,
    cut: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl Body for Cut {
    type Data = Bytes;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        if self.cut.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Some(Err("dine revoked this cluster".into())));
        }
        Pin::new(&mut self.inner)
            .poll_frame(cx)
            .map_err(|e| Box::new(e) as Self::Error)
    }
}

/// The placeholder token sandbox `sandbox` holds for cluster `credential`:
/// made from `key`, which only dined has, so it is the same after dined
/// restarts and differs for every sandbox and cluster.
pub fn placeholder(key: &[u8], sandbox: &str, credential: &str) -> String {
    let hk = hkdf::Hkdf::<sha2::Sha256>::new(Some(b"dine kube placeholder"), key);
    let mut out = [0u8; 24];
    hk.expand(format!("{sandbox}\0{credential}").as_bytes(), &mut out)
        .expect("24 bytes fit");
    format!(
        "dine-kube-{}",
        data_encoding::BASE32_NOPAD.encode(&out).to_lowercase()
    )
}

/// The address a sandbox's kubeconfig names: `dine-guest services` there.
pub fn guest_server() -> String {
    format!("https://127.0.0.1:{}", dine_proto::mux::KUBE_PORT)
}

/// One cluster as the sandbox's kubeconfig names it.
pub struct GuestCluster<'a> {
    /// What the context is called: the credential as its person knows it.
    pub name: &'a str,
    pub namespace: Option<&'a str>,
    pub placeholder: &'a str,
}

/// The kubeconfig a sandbox gets (JSON, which kubectl reads): one context
/// per cluster, every one pointing at dined's proxy with its placeholder,
/// over TLS with dined's service CA `ca_pem` (kubectl sends a token only
/// over TLS). Empty when there is none.
pub fn guest_kubeconfig(clusters: &[GuestCluster], ca_pem: &str) -> String {
    if clusters.is_empty() {
        return String::new();
    }
    let server = guest_server();
    let ctx = |c: &GuestCluster| {
        let mut context = serde_json::json!({ "cluster": c.name, "user": c.name });
        if let Some(ns) = c.namespace {
            context["namespace"] = ns.into();
        }
        serde_json::json!({ "name": c.name, "context": context })
    };
    serde_json::to_string_pretty(&serde_json::json!({
        "apiVersion": "v1",
        "kind": "Config",
        "current-context": clusters[0].name,
        "clusters": clusters.iter().map(|c| serde_json::json!({
            "name": c.name, "cluster": {
                "server": server,
                "certificate-authority-data": data_encoding::BASE64.encode(ca_pem.as_bytes()),
            }
        })).collect::<Vec<_>>(),
        "users": clusters.iter().map(|c| serde_json::json!({
            "name": c.name, "user": { "token": c.placeholder }
        })).collect::<Vec<_>>(),
        "contexts": clusters.iter().map(ctx).collect::<Vec<_>>(),
        "extensions": [{ "name": "dine-managed", "extension": { "by": "dine" } }],
    }))
    .expect("JSON")
}

impl Use {
    /// The audit log's entry for this request.
    pub fn entry(&self) -> dine_proto::audit::Entry {
        let mut what = match (&self.resource, &self.name) {
            (Some(r), Some(n)) => format!("{r}/{n}"),
            (Some(r), None) => r.clone(),
            (None, _) => self.path.split('?').next().unwrap_or("").to_owned(),
        };
        if let Some(s) = &self.subresource {
            what = format!("{what}/{s}");
        }
        if let Some(ns) = self
            .namespace
            .as_ref()
            .filter(|_| self.resource.as_deref() != Some("namespaces"))
        {
            what = format!("{what} in {ns}");
        }
        dine_proto::audit::Entry {
            at: self.at,
            service: "kubernetes".into(),
            credential: self.credential.clone(),
            action: self.verb.clone(),
            resource: what,
            path: self.path.clone(),
            status: self.status,
            refused: self.refused.clone(),
        }
    }
}
