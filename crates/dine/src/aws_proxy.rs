//! The AWS API proxy dined runs for a sandbox granted an AWS account. The
//! sandbox's AWS CLI and SDKs point here (`AWS_ENDPOINT_URL`) with a dummy
//! access key and secret made for that sandbox. The proxy checks each
//! request's SigV4 signature with the dummy secret, which proves the
//! sandbox sent it, checks it against the grant's limits, and signs it
//! again with the real keys, which never enter the sandbox. Nothing that
//! works as a credential is ever handed to the sandbox, not even a
//! short-lived one: what cannot be done by re-signing is refused.
//!
//! Refused, with a reason: presigned URLs (they would be signed with the
//! dummy key), SigV4a, chunk-signed uploads
//! (`STREAMING-AWS4-HMAC-SHA256-PAYLOAD`, each chunk chained to the dummy
//! signature), event streams, and calls whose answer is a credential
//! (STS other than GetCallerIdentity and friends, IAM access keys and
//! passwords, Secrets Manager values, registry tokens, S3 Express
//! sessions). Refused too, unless the account's action list names the
//! call itself (`runs_code_or_changes_trust`): calls that run code holding
//! a role (an SSM command, a Lambda function's code or invocation, an ECS
//! task, a build, a stack, an instance with a role or new user data, a
//! schedule, a state machine, a Glue or Batch job), whose output could
//! carry that role's keys out encoded past any masking, and calls that
//! could let an outside account in (every IAM, Organizations, Roles
//! Anywhere, Identity Center and RAM write; resource policies, grants and
//! ACLs). Each call is named as its service reads it (`Protocol`): a REST
//! call by method and path, never by an `X-Amz-Target` or `Action` the
//! sandbox added. Other writes pass: agents deploy with these accounts,
//! and the role's own policy is the first limit. Unsigned trailer uploads
//! (`STREAMING-UNSIGNED-PAYLOAD-TRAILER`) work: only the headers are
//! signed.
//!
//! The real access key, secret and session token are masked out of every
//! answer (headers and body), so an error that echoes them, as S3's
//! SignatureDoesNotMatch does, cannot carry them into the sandbox.
//!
//! Revoking a grant (`Proxy::set` without it) refuses its dummy key from
//! then on and cuts its open downloads and streams.
//!
//! An account added with only an access key is signed with GetSessionToken
//! session credentials, which AWS refuses for every IAM call and for STS
//! other than GetCallerIdentity (`needs_long_lived_key`). Those few calls,
//! once checked here, go to the proxy's relay instead (`Relayed`), and the
//! control plane signs them with the long-lived key (`sign_with_key`)
//! after checking them again. The key never leaves the control plane.

use crate::scrub::{Scrub, mask};
use http_body_util::BodyExt;
use http_body_util::combinators::UnsyncBoxBody;
use hyper::body::{Body, Bytes, Frame, Incoming};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use sha2::{Digest, Sha256};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncWrite};

const CONNECT: Duration = Duration::from_secs(15);
/// Bodies up to this size are read whole and checked before anything goes
/// upstream. Larger ones must declare their hash (or be unsigned) and are
/// checked as they stream.
pub const BUFFERED: usize = 16 << 20;
/// How far a request's `X-Amz-Date` may be from now, as AWS allows.
const SKEW: i64 = 15 * 60;

/// AWS keys. The real ones live only in dined.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Credentials(..)")
    }
}

/// What a sandbox may do in the account, past what the keys allow.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Limits {
    /// Signing names (`s3`, `ec2`, `sts`). Empty: every service.
    pub services: Vec<String>,
    /// Empty: every region. Global services (IAM, Route 53, CloudFront,
    /// Organizations) have none and are not held to it.
    pub regions: Vec<String>,
    /// The only actions, `service:Action` with `*` for any run of letters
    /// (`s3:Get*`). Empty: every action dine lets through.
    pub actions: Vec<String>,
}

/// Whether `pattern` (`s3:Get*`) names `action` (`s3:GetObject`), in any
/// letter case.
fn action_matches(pattern: &str, action: &str) -> bool {
    let (p, a) = (pattern.to_ascii_lowercase(), action.to_ascii_lowercase());
    let parts: Vec<&str> = p.split('*').collect();
    let [first, middle @ .., last] = parts.as_slice() else {
        return p == a;
    };
    if parts.len() == 1 {
        return p == a;
    }
    let Some(mut rest) = a.strip_prefix(first) else {
        return false;
    };
    for m in middle {
        match rest.find(m) {
            Some(i) => rest = &rest[i + m.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// Where requests go instead of AWS's own endpoints: tests, or an
/// S3-compatible store. Every service goes to it, path-style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// `https://host[:port]`.
    pub url: String,
    /// The CA that signs its certificate, PEM. `None`: the public web roots.
    pub ca: Option<String>,
}

/// One AWS account granted to the sandbox.
#[derive(Clone, PartialEq, Eq)]
pub struct Grant {
    /// The credential's vault name.
    pub credential: String,
    /// The dummy access key id the sandbox holds.
    pub access_key_id: String,
    /// The dummy secret the sandbox signs with.
    pub secret_access_key: String,
    /// The keys requests are signed with upstream.
    pub real: Credentials,
    pub limits: Limits,
    /// `None`: AWS's endpoints.
    pub endpoint: Option<Endpoint>,
    /// `real` is a GetSessionToken session of a long-lived access key:
    /// calls it cannot make (`needs_long_lived_key`) go to the relay.
    pub key_relay: bool,
}

/// Signs and sends a checked request with an account's long-lived key,
/// on the control plane (`sign_with_key`), and hands back AWS's answer.
pub type Relay = Arc<
    dyn Fn(Relayed) -> Pin<Box<dyn Future<Output = Result<Answered, String>> + Send>> + Send + Sync,
>;

/// A request the sandbox signed and the proxy checked, for the control
/// plane to sign with the long-lived key. Holds nothing secret of dine's.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Relayed {
    pub credential: String,
    pub method: String,
    pub path_query: String,
    /// The request's headers, without those dine sets or drops.
    pub headers: Vec<(String, String)>,
    /// The headers the sandbox signed.
    pub signed: Vec<String>,
    pub payload_hash: String,
    /// The signing name and region AWS is asked in.
    pub service: String,
    pub region: String,
    /// Base64.
    pub body: String,
}

/// AWS's answer to a [`Relayed`] request, with the key masked out.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Answered {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// Base64.
    pub body: String,
}

/// The most of an answer a relayed call brings back. IAM and STS answer
/// in kilobytes.
const RELAYED_MAX: usize = 4 << 20;

/// Whether GetSessionToken credentials (with no MFA) cannot make this
/// call, so it needs the long-lived key: every IAM call, and every STS
/// call but GetCallerIdentity. AWS: "You cannot call any IAM API
/// operations unless MFA authentication information is included in the
/// request. You cannot call any AWS STS API except AssumeRole,
/// GetCallerIdentity, ..." (STS API reference, GetSessionToken). The other
/// STS calls it names hand back credentials and are refused anyway.
pub fn needs_long_lived_key(service: &str, actions: &[String]) -> bool {
    match service {
        "iam" => true,
        "sts" => !actions
            .iter()
            .all(|a| a.eq_ignore_ascii_case("GetCallerIdentity")),
        _ => false,
    }
}

impl std::fmt::Debug for Grant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Grant")
            .field("credential", &self.credential)
            .field("access_key_id", &self.access_key_id)
            .field("limits", &self.limits)
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

/// One request a sandbox made, for its audit log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    pub credential: String,
    /// The signing name: `s3`, `ec2`, `sts`.
    pub service: String,
    /// The API action (`GetObject`, `DescribeInstances`), or method and
    /// path when the proxy cannot tell.
    pub action: String,
    pub region: String,
    /// `bucket/key` for S3, else the path. Empty for `/`.
    pub resource: String,
    pub path: String,
    /// AWS's answer, if it was asked.
    pub status: Option<u16>,
    /// Why the proxy refused it, if it did.
    pub refused: Option<String>,
    /// Unix seconds.
    pub at: u64,
}

impl Use {
    /// The audit log's entry for this request.
    pub fn entry(&self) -> dine_proto::audit::Entry {
        let what = if self.resource.is_empty() {
            self.service.clone()
        } else {
            self.resource.clone()
        };
        dine_proto::audit::Entry {
            at: self.at,
            service: "aws".into(),
            credential: self.credential.clone(),
            action: format!("{}:{}", self.service, self.action),
            resource: if self.region.is_empty() {
                what
            } else {
                format!("{what} in {}", self.region)
            },
            path: self.path.clone(),
            status: self.status,
            refused: self.refused.clone(),
        }
    }
}

/// Where a service's requests go: host, and the region to sign for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub region: String,
}

/// Services with one endpoint for the whole partition.
fn global(service: &str) -> bool {
    matches!(service, "iam" | "route53" | "cloudfront" | "organizations")
}

fn name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// AWS's endpoint for signing name `service` in `region`: mostly
/// `{service}.{region}.amazonaws.com`, with the exceptions below. S3 goes
/// path-style to `s3.{region}.amazonaws.com`.
pub fn target(service: &str, region: &str) -> Result<Target, String> {
    if !name_ok(service) || !name_ok(region) {
        return Err(format!(
            "{service:?} in {region:?} is not an AWS service and region"
        ));
    }
    let cn = region.starts_with("cn-");
    let gov = region.starts_with("us-gov-");
    let suffix = if cn {
        "amazonaws.com.cn"
    } else {
        "amazonaws.com"
    };
    let at = |host: String, region: &str| {
        Ok(Target {
            host,
            region: region.into(),
        })
    };
    match service {
        "iam" if cn => at("iam.cn-north-1.amazonaws.com.cn".into(), "cn-north-1"),
        "iam" if gov => at("iam.us-gov.amazonaws.com".into(), "us-gov-west-1"),
        "iam" => at("iam.amazonaws.com".into(), "us-east-1"),
        s if global(s) && (cn || gov) => Err(format!(
            "dine does not know {s}'s endpoint in {region}'s partition"
        )),
        "route53" => at("route53.amazonaws.com".into(), "us-east-1"),
        "cloudfront" => at("cloudfront.amazonaws.com".into(), "us-east-1"),
        "organizations" => at("organizations.us-east-1.amazonaws.com".into(), "us-east-1"),
        "ses" => at(format!("email.{region}.{suffix}"), region),
        "ecr" => at(format!("api.ecr.{region}.{suffix}"), region),
        "ecr-public" => at(format!("api.ecr-public.{region}.{suffix}"), region),
        "mobiletargeting" => at(format!("pinpoint.{region}.{suffix}"), region),
        s => at(format!("{s}.{region}.{suffix}"), region),
    }
}

/// Calls whose answer is a credential, or that make one the sandbox
/// would know. `actions` are every action the request names; `decrypts`
/// whether it asks SSM to decrypt (or its body could not be read).
fn hands_back_credentials(
    service: &str,
    actions: &[String],
    path: &str,
    decrypts: bool,
) -> Option<String> {
    const STS_OK: &[&str] = &[
        "GetCallerIdentity",
        "GetAccessKeyInfo",
        "DecodeAuthorizationMessage",
    ];
    let denied: &[&str] = match service {
        "iam" => &[
            "CreateAccessKey",
            "CreateLoginProfile",
            "UpdateLoginProfile",
            "CreateServiceSpecificCredential",
            "ResetServiceSpecificCredential",
            "CreateVirtualMFADevice",
            "UploadSSHPublicKey",
        ],
        "ec2" => &["CreateKeyPair", "GetPasswordData"],
        "ec2-instance-connect" => &["SendSSHPublicKey", "SendSerialConsoleSSHPublicKey"],
        "ssm" if decrypts => &[
            "StartSession",
            "GetParameter",
            "GetParameters",
            "GetParametersByPath",
            "GetParameterHistory",
        ],
        "ssm" => &["StartSession"],
        "iot" => &["CreateKeysAndCertificate", "CreateProvisioningClaim"],
        "secretsmanager" => &["GetSecretValue", "BatchGetSecretValue"],
        "ecr" | "ecr-public" | "codeartifact" => &["GetAuthorizationToken"],
        "cognito-identity" => &[
            "GetCredentialsForIdentity",
            "GetOpenIdToken",
            "GetOpenIdTokenForDeveloperIdentity",
        ],
        "redshift" => &["GetClusterCredentials", "GetClusterCredentialsWithIAM"],
        "redshift-serverless" => &["GetCredentials"],
        "lightsail" => &[
            "GetInstanceAccessDetails",
            "GetRelationalDatabaseMasterUserPassword",
            "CreateBucketAccessKey",
        ],
        "sso" => &["GetRoleCredentials"],
        _ => &[],
    };
    let why = |a: &str| {
        Some(format!(
            "{service}:{a} would hand a credential to the sandbox; dine keeps AWS credentials outside it"
        ))
    };
    if service == "s3express" {
        return Some(
            "S3 Express sessions would hand a credential to the sandbox; dine does not support them"
                .into(),
        );
    }
    if service == "sts" {
        if actions.is_empty() {
            return why("(unknown action)");
        }
        for a in actions {
            if !STS_OK.iter().any(|ok| ok.eq_ignore_ascii_case(a)) {
                return why(a);
            }
        }
        return None;
    }
    if service == "codeartifact" && path.trim_end_matches('/') == "/v1/authorization-token" {
        return why("GetAuthorizationToken");
    }
    // IoT's REST calls name no action: the path says.
    if service == "iot" {
        let p = path.trim_end_matches('/');
        if p == "/keys-and-certificate" {
            return why("CreateKeysAndCertificate");
        }
        if p.starts_with("/provisioning-templates/") && p.ends_with("/provisioning-claim") {
            return why("CreateProvisioningClaim");
        }
        return None;
    }
    // A service with actions that hand back credentials, called with no
    // action dine can read, could be any of them.
    if !denied.is_empty() && actions.is_empty() && service != "codeartifact" {
        return why("(unknown action)");
    }
    actions
        .iter()
        .find(|a| denied.iter().any(|d| d.eq_ignore_ascii_case(a)))
        .and_then(|a| why(a))
}

/// How a service names its calls, as AWS reads them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Protocol {
    /// By `Action` (the query protocol: EC2, IAM, STS) or by
    /// `X-Amz-Target` (the JSON protocol: SSM, KMS). Some (SQS) take
    /// either, so either may name the call, never both at once: a call
    /// named by a field its service does not read fails at AWS.
    Rpc,
    /// By method and path alone (S3, Lambda). AWS reads no
    /// `X-Amz-Target` or `Action` there, so a request carrying one is
    /// refused rather than named by it.
    Rest,
    /// A service dine does not know: RPC at the root path, where AWS's
    /// SDKs send RPC calls, REST anywhere else.
    Unknown,
}

fn protocol(service: &str) -> Protocol {
    match service {
        "s3" | "s3-object-lambda" | "s3-outposts" | "lambda" | "rolesanywhere" | "iot"
        | "codeartifact" | "sso" | "scheduler" | "batch" | "ram" | "apigateway" | "eks"
        | "elasticfilesystem" | "glacier" | "route53" | "cloudfront" | "appsync" => Protocol::Rest,
        "ec2"
        | "iam"
        | "sts"
        | "autoscaling"
        | "elasticbeanstalk"
        | "sns"
        | "sqs"
        | "cloudformation"
        | "rds"
        | "redshift"
        | "elasticloadbalancing"
        | "elasticache"
        | "ssm"
        | "ecs"
        | "codebuild"
        | "organizations"
        | "events"
        | "states"
        | "glue"
        | "sagemaker"
        | "apprunner"
        | "sso-admin"
        | "identitystore"
        | "secretsmanager"
        | "kms"
        | "ecr"
        | "ecr-public"
        | "ec2-instance-connect"
        | "cognito-identity"
        | "lightsail"
        | "redshift-serverless"
        | "logs"
        | "dynamodb"
        | "kinesis" => Protocol::Rpc,
        _ => Protocol::Unknown,
    }
}

/// A path's segments, each decoded as AWS reads it.
fn segments(path: &str) -> Vec<String> {
    path.split('/')
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(&sigv4::decode(s)).into_owned())
        .collect()
}

/// What call a REST request is, from its method and path, for the
/// services dine names that way.
fn rest_action(
    service: &str,
    method: &Method,
    path: &str,
    query: &str,
    headers: &HeaderMap,
) -> Option<String> {
    let segs = segments(path);
    let segs: Vec<&str> = segs.iter().map(String::as_str).collect();
    let m = method.as_str();
    let name = match (service, m, segs.as_slice()) {
        ("s3", ..) => return Some(s3_action(method, path, query, headers)),
        ("lambda", ..) => lambda_action(method, &segs)?,
        ("rolesanywhere", ..) => rolesanywhere_action(method, &segs)?,
        ("scheduler", "GET", ["schedules"]) => "ListSchedules",
        ("scheduler", "POST", ["schedules", _]) => "CreateSchedule",
        ("scheduler", "PUT", ["schedules", _]) => "UpdateSchedule",
        ("scheduler", "GET", ["schedules", _]) => "GetSchedule",
        ("scheduler", "DELETE", ["schedules", _]) => "DeleteSchedule",
        // Each call its own path: /v1/submitjob, /createresourceshare.
        ("batch", "POST", ["v1", op]) | ("ram", "POST", [op]) => op,
        _ => return None,
    };
    Some(name.to_owned())
}

/// What Lambda call a REST request is, from its method and path: the calls
/// that make, change or run a function's code or share it, and the common
/// reads.
fn lambda_action(method: &Method, segs: &[&str]) -> Option<&'static str> {
    let segs: Vec<String> = segs.iter().map(|s| s.to_ascii_lowercase()).collect();
    let segs: Vec<&str> = segs.iter().map(String::as_str).collect();
    Some(match (method.as_str(), segs.as_slice()) {
        ("GET", [_, "functions"]) => "ListFunctions",
        ("POST", [_, "functions"]) => "CreateFunction",
        ("GET", [_, "functions", _]) => "GetFunction",
        ("DELETE", [_, "functions", _]) => "DeleteFunction",
        ("PUT", [_, "functions", _, "code"]) => "UpdateFunctionCode",
        ("GET", [_, "functions", _, "configuration"]) => "GetFunctionConfiguration",
        ("PUT", [_, "functions", _, "configuration"]) => "UpdateFunctionConfiguration",
        ("POST", [_, "functions", _, "invocations"]) => "Invoke",
        ("POST", [_, "functions", _, "invoke-async"]) => "InvokeAsync",
        ("POST", [_, "functions", _, "response-streaming-invocations"]) => {
            "InvokeWithResponseStream"
        }
        ("GET", [_, "functions", _, "url"]) => "GetFunctionUrlConfig",
        ("POST", [_, "functions", _, "url"]) => "CreateFunctionUrlConfig",
        ("PUT", [_, "functions", _, "url"]) => "UpdateFunctionUrlConfig",
        ("POST", [_, "functions", _, "policy"]) => "AddPermission",
        ("POST", [_, "layers", _, "versions", _, "policy"]) => "AddLayerVersionPermission",
        _ => return None,
    })
}

/// What IAM Roles Anywhere call a REST request is, for the ones that
/// change who may act as the account.
fn rolesanywhere_action(method: &Method, segs: &[&str]) -> Option<&'static str> {
    Some(match (method.as_str(), segs) {
        ("GET", ["trustanchors"]) => "ListTrustAnchors",
        ("POST", ["trustanchors"]) => "CreateTrustAnchor",
        ("GET", ["profiles"]) => "ListProfiles",
        ("POST", ["profiles"]) => "CreateProfile",
        ("POST", ["crls"]) => "ImportCrl",
        _ => return None,
    })
}

/// A request's parameters, for checks on their names and values.
struct Fields<'a> {
    /// The query's pairs and, for an RPC service, a form body's, decoded.
    pairs: Vec<(String, String)>,
    /// The body, if dine read it whole.
    body: Option<&'a [u8]>,
}

impl Fields<'_> {
    /// Whether a parameter's name contains `part`, in any letter case.
    fn name_has(&self, part: &str) -> bool {
        self.pairs
            .iter()
            .any(|(k, _)| k.to_ascii_lowercase().contains(part))
    }

    /// Whether parameter `name` is `value`, in any letter case.
    fn is(&self, name: &str, value: &str) -> bool {
        self.pairs
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case(name) && v.eq_ignore_ascii_case(value))
    }

    /// Whether the request names `word`: as a parameter's value
    /// (`AttributeName=Policy`) or as a key in its JSON body
    /// (`{"Attributes":{"Policy":..}}`). A body dine did not read could.
    fn names(&self, word: &str) -> bool {
        fn has_key(v: &serde_json::Value, word: &str) -> bool {
            match v {
                serde_json::Value::Object(m) => m
                    .iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case(word) || has_key(v, word)),
                serde_json::Value::Array(a) => a.iter().any(|v| has_key(v, word)),
                _ => false,
            }
        }
        let Some(body) = self.body else {
            return true;
        };
        self.pairs.iter().any(|(_, v)| v.eq_ignore_ascii_case(word))
            || serde_json::from_slice::<serde_json::Value>(body).is_ok_and(|v| has_key(&v, word))
    }
}

/// One checked request, as the code-running and trust checks see it.
struct Asked<'a> {
    service: &'a str,
    /// The call's name, or empty when dine cannot tell.
    action: &'a str,
    method: &'a Method,
    path: &'a str,
    query: &'a str,
    headers: &'a HeaderMap,
    fields: &'a Fields<'a>,
}

/// Calls, in whichever service has them, that let another account (or
/// anyone) use a resource: a resource policy, a permission, a grant.
const SHARES: &[&str] = &[
    "PutResourcePolicy",
    "AddPermission",
    "PutPermission",
    "CreateGrant",
    "PutKeyPolicy",
    "SetRepositoryPolicy",
    "PutRegistryPolicy",
    "AddLayerVersionPermission",
    "PutDestinationPolicy",
    "ModifyDocumentPermission",
];

/// Whether call `c` would run code that holds a role's credentials, whose
/// output (a command's, a function's answer, a build's log) can carry them
/// out encoded past any masking, or give another account or anyone
/// lasting access: if so, the call's name (`s3:PutObjectAcl`) and why.
/// Every IAM, Organizations, Roles Anywhere, IAM Identity Center, Identity
/// Store and RAM write is such a call, and so is every SageMaker, App
/// Runner and Elastic Beanstalk write: running code is what they are for.
fn runs_code_or_changes_trust(c: &Asked) -> Option<(String, String)> {
    let (service, action) = (c.service, c.action);
    let a = action.to_ascii_lowercase();
    let is = |names: &[&str]| names.iter().any(|n| n.eq_ignore_ascii_case(action));
    let param = |p: &str| c.fields.name_has(p);
    let reads = |prefixes: &[&str]| prefixes.iter().any(|p| a.starts_with(p));
    let mut called = action.to_owned();
    let runs = is(SHARES)
        || match service {
            "ssm" => is(&[
                "SendCommand",
                "StartAutomationExecution",
                "StartSession",
                "StartChangeRequestExecution",
                "CreateAssociation",
                "CreateAssociationBatch",
                "UpdateAssociation",
                "StartAssociationsOnce",
                "RegisterTaskWithMaintenanceWindow",
                "UpdateMaintenanceWindowTask",
                "CreateDocument",
                "UpdateDocument",
                "UpdateDocumentDefaultVersion",
            ]),
            "lambda" => is(&[
                "CreateFunction",
                "UpdateFunctionCode",
                "UpdateFunctionConfiguration",
                "Invoke",
                "InvokeAsync",
                "InvokeWithResponseStream",
                "CreateFunctionUrlConfig",
                "UpdateFunctionUrlConfig",
            ]),
            "ecs" => is(&[
                "RunTask",
                "StartTask",
                "ExecuteCommand",
                "CreateService",
                "UpdateService",
                "CreateTaskSet",
                "RegisterTaskDefinition",
            ]),
            "codebuild" => is(&[
                "StartBuild",
                "StartBuildBatch",
                "RetryBuild",
                "RetryBuildBatch",
                "CreateProject",
                "UpdateProject",
            ]),
            "cloudformation" => is(&[
                "CreateStack",
                "UpdateStack",
                "CreateChangeSet",
                "ExecuteChangeSet",
                "CreateStackSet",
                "UpdateStackSet",
                "CreateStackInstances",
            ]),
            // An instance with a role: named, or in a launch template that
            // may name one (a fleet's, a new or newly default version's);
            // a role given to one; new user data on one.
            "ec2" => {
                is(&[
                    "AssociateIamInstanceProfile",
                    "ReplaceIamInstanceProfileAssociation",
                    "CreateLaunchTemplate",
                    "CreateLaunchTemplateVersion",
                    "ModifyLaunchTemplate",
                    "CreateFleet",
                    "RequestSpotFleet",
                    "RequestSpotInstances",
                ]) || param("iaminstanceprofile")
                    || (is(&["RunInstances"]) && param("launchtemplate"))
                    || (is(&["ModifyInstanceAttribute"])
                        && (param("userdata") || c.fields.is("Attribute", "userData")))
            }
            "autoscaling" => is(&[
                "CreateLaunchConfiguration",
                "CreateAutoScalingGroup",
                "UpdateAutoScalingGroup",
                "StartInstanceRefresh",
            ]),
            "scheduler" => is(&["CreateSchedule", "UpdateSchedule"]),
            "events" => is(&["PutTargets"]),
            "states" => is(&[
                "CreateStateMachine",
                "UpdateStateMachine",
                "StartExecution",
                "StartSyncExecution",
                "RedriveExecution",
                "TestState",
            ]),
            "glue" => is(&[
                "CreateJob",
                "UpdateJob",
                "StartJobRun",
                "CreateSession",
                "RunStatement",
                "CreateDevEndpoint",
                "UpdateDevEndpoint",
                "CreateTrigger",
                "UpdateTrigger",
                "StartTrigger",
                "StartWorkflowRun",
                "ResumeWorkflowRun",
                "CreateUserDefinedFunction",
                "UpdateUserDefinedFunction",
            ]),
            "batch" => is(&[
                "SubmitJob",
                "RegisterJobDefinition",
                "CreateComputeEnvironment",
                "UpdateComputeEnvironment",
            ]),
            "kms" => is(&["CreateKey", "ReplicateKey"]) && c.fields.names("Policy"),
            "sns" => is(&["CreateTopic", "SetTopicAttributes"]) && c.fields.names("Policy"),
            "sqs" => is(&["CreateQueue", "SetQueueAttributes"]) && c.fields.names("Policy"),
            "s3" => match s3_shares(c) {
                Some(n) => {
                    called = n.to_owned();
                    true
                }
                None => false,
            },
            "iam" => !reads(&["get", "list", "generate", "simulate"]),
            "organizations" => !reads(&["describe", "list"]),
            "rolesanywhere" => *c.method != Method::GET && *c.method != Method::HEAD,
            "sso-admin" => !reads(&["describe", "list", "get"]),
            "identitystore" => !reads(&["describe", "list", "get", "ismemberingroups"]),
            "ram" => !reads(&["get", "list"]),
            "sagemaker" => !reads(&[
                "describe",
                "list",
                "search",
                "get",
                "batchdescribe",
                "batchget",
                "query",
            ]),
            "apprunner" => !reads(&["describe", "list"]),
            "elasticbeanstalk" => !reads(&["describe", "list", "check", "validate", "retrieve"]),
            _ => false,
        };
    runs.then(|| {
        let name = match called.as_str() {
            "" => format!("{service}:{}", c.method),
            a => format!("{service}:{a}"),
        };
        let why = format!(
            "{name} runs code holding the account's role or changes who may act as the account; \
             dine refuses it unless the account's action list names {name} itself"
        );
        (name, why)
    })
}

/// The S3 call, if any, that would let another account or anyone at a
/// bucket or object: a policy, an ACL (as a call, or as `x-amz-acl` or
/// `x-amz-grant-*` on a write), or a public access block changed.
fn s3_shares(c: &Asked) -> Option<&'static str> {
    if *c.method == Method::GET || *c.method == Method::HEAD {
        return None;
    }
    const NAMED: &[&str] = &[
        "PutBucketPolicy",
        "PutBucketAcl",
        "PutObjectAcl",
        "PutPublicAccessBlock",
        "DeletePublicAccessBlock",
        "PutAccessPointPolicy",
        "PutMultiRegionAccessPointPolicy",
    ];
    if let Some(n) = NAMED.iter().find(|n| n.eq_ignore_ascii_case(c.action)) {
        return Some(n);
    }
    let segs = segments(c.path);
    let object = segs.len() > 1;
    let acl = if object {
        "PutObjectAcl"
    } else {
        "PutBucketAcl"
    };
    // S3 Control: any policy or public access block under it.
    if segs.first().is_some_and(|s| s == "v20180820") {
        let p = segs.join("/").to_ascii_lowercase();
        return if p.contains("policy") {
            Some("PutAccessPointPolicy")
        } else if p.contains("publicaccessblock") {
            Some("PutPublicAccessBlock")
        } else {
            None
        };
    }
    // Every subresource, however many the query names: S3 picks one.
    let keys: Vec<String> = form_urlencoded::parse(c.query.as_bytes())
        .map(|(k, _)| k.to_ascii_lowercase())
        .collect();
    let has = |k: &str| keys.iter().any(|x| x == k);
    if has("policy") && *c.method != Method::DELETE {
        return Some("PutBucketPolicy");
    }
    if has("acl") {
        return Some(acl);
    }
    if has("publicaccessblock") {
        return Some("PutPublicAccessBlock");
    }
    let private = |v: &HeaderValue| {
        matches!(
            v.to_str().unwrap_or("?"),
            "private" | "bucket-owner-read" | "bucket-owner-full-control"
        )
    };
    let grants = c
        .headers
        .keys()
        .any(|k| k.as_str().starts_with("x-amz-grant-"))
        || c.headers.get_all("x-amz-acl").iter().any(|v| !private(v));
    grants.then_some(acl)
}

/// What S3 call a path-style request is, for the audit log and action
/// limits.
fn s3_action(method: &Method, path: &str, query: &str, headers: &HeaderMap) -> String {
    let keys: Vec<String> = form_urlencoded::parse(query.as_bytes())
        .map(|(k, _)| k.into_owned())
        .collect();
    let has = |k: &str| keys.iter().any(|x| x == k);
    let trimmed = path.trim_start_matches('/');
    let m = method.as_str();
    if trimmed.is_empty() {
        return if m == "GET" { "ListBuckets" } else { m }.to_owned();
    }
    let segs = segments(path);
    let segs: Vec<&str> = segs.iter().map(String::as_str).collect();
    if segs.first() == Some(&"v20180820") {
        // S3 Control.
        return match (m, segs.as_slice()) {
            ("PUT", [_, "accesspoint", _, "policy"]) => "PutAccessPointPolicy",
            ("PUT", [_, "bucket", _, "policy"]) => "PutBucketPolicy",
            ("POST", [_, "async-requests", "mrap", "put-policy"]) => {
                "PutMultiRegionAccessPointPolicy"
            }
            ("PUT", [_, "configuration", "publicAccessBlock"]) => "PutPublicAccessBlock",
            ("DELETE", [_, "configuration", "publicAccessBlock"]) => "DeletePublicAccessBlock",
            _ => return format!("{m} {path}"),
        }
        .to_owned();
    }
    let object = trimmed.split_once('/').is_some_and(|(_, k)| !k.is_empty());
    if object {
        let plain = |k: &str| {
            matches!(
                k,
                "uploadId" | "partNumber" | "versionId" | "uploads" | "x-id" | "select-type"
            ) || k.starts_with("response-")
        };
        let subs: Vec<&str> = keys
            .iter()
            .map(String::as_str)
            .filter(|k| !plain(k))
            .collect();
        let a = match (m, subs.as_slice()) {
            ("GET", []) => "GetObject",
            ("HEAD", []) => "HeadObject",
            ("DELETE", []) if has("uploadId") => "AbortMultipartUpload",
            ("DELETE", []) => "DeleteObject",
            ("POST", []) if has("uploads") => "CreateMultipartUpload",
            ("POST", []) if has("uploadId") => "CompleteMultipartUpload",
            ("PUT", []) if has("uploadId") => "UploadPart",
            ("PUT", []) if headers.contains_key("x-amz-copy-source") => "CopyObject",
            ("PUT", []) => "PutObject",
            ("GET", ["acl"]) => "GetObjectAcl",
            ("PUT", ["acl"]) => "PutObjectAcl",
            ("GET", ["tagging"]) => "GetObjectTagging",
            ("PUT", ["tagging"]) => "PutObjectTagging",
            ("DELETE", ["tagging"]) => "DeleteObjectTagging",
            ("GET", ["attributes"]) => "GetObjectAttributes",
            ("GET", ["retention"]) => "GetObjectRetention",
            ("PUT", ["retention"]) => "PutObjectRetention",
            ("GET", ["legal-hold"]) => "GetObjectLegalHold",
            ("PUT", ["legal-hold"]) => "PutObjectLegalHold",
            ("POST", ["restore"]) => "RestoreObject",
            ("POST", ["select"]) => "SelectObjectContent",
            (_, []) => m,
            _ => return format!("{m} ?{}", subs.join("&")),
        };
        return a.to_owned();
    }
    let list = |k: &str| {
        matches!(
            k,
            "list-type"
                | "prefix"
                | "delimiter"
                | "max-keys"
                | "continuation-token"
                | "start-after"
                | "marker"
                | "encoding-type"
                | "fetch-owner"
                | "x-id"
        )
    };
    if let Some(sub) = keys.iter().find(|k| !list(k)) {
        return match (m, sub.as_str()) {
            ("GET", "policy") => "GetBucketPolicy",
            ("PUT", "policy") => "PutBucketPolicy",
            ("DELETE", "policy") => "DeleteBucketPolicy",
            ("GET", "acl") => "GetBucketAcl",
            ("PUT", "acl") => "PutBucketAcl",
            ("GET", "publicAccessBlock") => "GetPublicAccessBlock",
            ("PUT", "publicAccessBlock") => "PutPublicAccessBlock",
            ("DELETE", "publicAccessBlock") => "DeletePublicAccessBlock",
            _ => return format!("{m} ?{sub}"),
        }
        .to_owned();
    }
    match m {
        "GET" => "ListObjects",
        "HEAD" => "HeadBucket",
        "PUT" => "CreateBucket",
        "DELETE" => "DeleteBucket",
        _ => m,
    }
    .to_owned()
}

/// The values named `name` in a query string or form body, decoded.
fn params(s: &[u8], name: &str) -> Vec<String> {
    form_urlencoded::parse(s)
        .filter(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.into_owned())
        .collect()
}

/// The dummy keys sandbox `sandbox` holds for credential `credential`:
/// made from `key`, which only dined has, so they are the same after
/// dined restarts and differ for every sandbox and credential. They sign
/// requests to this proxy and nothing else.
pub fn placeholder(key: &[u8], sandbox: &str, credential: &str) -> (String, String) {
    let hk = hkdf::Hkdf::<Sha256>::new(Some(b"dine aws placeholder"), key);
    let mut out = [0u8; 40];
    hk.expand(format!("{sandbox}\0{credential}").as_bytes(), &mut out)
        .expect("40 bytes fit");
    let id = data_encoding::BASE32_NOPAD.encode(&out[..10]);
    let secret = data_encoding::BASE32_NOPAD.encode(&out[10..]);
    (
        format!("DINE{}", &id[..16]),
        format!("dine{}", &secret[..36]),
    )
}

/// The address a sandbox's `AWS_ENDPOINT_URL` names.
pub fn guest_endpoint() -> String {
    format!("https://127.0.0.1:{}", dine_proto::mux::AWS_PORT)
}

type Out = UnsyncBoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;
type Log = Box<dyn Fn(Use) + Send + Sync>;

struct Live {
    grant: Grant,
    tls: Result<Arc<rustls::ClientConfig>, String>,
    cut: tokio::sync::watch::Sender<bool>,
    /// The real key, secret and token: masked out of every answer.
    secrets: Arc<Vec<Vec<u8>>>,
}

impl Live {
    fn cut(&self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let mut rx = self.cut.subscribe();
        Box::pin(async move {
            let _ = rx.wait_for(|c| *c).await;
        })
    }
}

/// One sandbox's proxy: the accounts it holds now, and its audit log.
pub struct Proxy {
    grants: Mutex<Vec<Arc<Live>>>,
    log: Log,
    /// Where calls a session cannot make go (`Grant::key_relay`).
    relay: Option<Relay>,
}

/// How the sandbox's request says its body was signed.
enum Payload {
    /// No `x-amz-content-sha256`: the body's hash is signed.
    Hashed,
    /// The declared SHA-256 of the body, hex.
    Declared(String),
    /// `UNSIGNED-PAYLOAD` or `STREAMING-UNSIGNED-PAYLOAD-TRAILER`.
    Unsigned(&'static str),
}

/// A refusal, as AWS would answer one.
struct Refusal {
    status: StatusCode,
    code: &'static str,
    message: String,
}

fn refuse(status: StatusCode, code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal {
        status,
        code,
        message: message.into(),
    }
}

impl Proxy {
    pub fn new(log: Log) -> Proxy {
        Proxy {
            grants: Mutex::default(),
            log,
            relay: None,
        }
    }

    /// Sends the calls an access key's session cannot make to `relay`.
    pub fn with_relay(mut self, relay: Relay) -> Proxy {
        self.relay = Some(relay);
        self
    }

    /// The accounts the sandbox holds from now on. One that is gone, or
    /// changed (new real keys too), is cut: its open streams end.
    pub fn set(&self, grants: Vec<Grant>) {
        let mut held = self.grants.lock().unwrap();
        let mut next = Vec::new();
        for g in grants {
            match held.iter().position(|l| l.grant == g) {
                Some(i) => next.push(held.remove(i)),
                None => {
                    let r = &g.real;
                    let secrets = [
                        Some(&r.access_key_id),
                        Some(&r.secret_access_key),
                        r.session_token.as_ref(),
                    ]
                    .into_iter()
                    .flatten()
                    .filter(|s| !s.is_empty())
                    .map(|s| s.as_bytes().to_vec())
                    .collect();
                    next.push(Arc::new(Live {
                        tls: tls_config(g.endpoint.as_ref().and_then(|e| e.ca.as_deref())),
                        grant: g,
                        cut: tokio::sync::watch::channel(false).0,
                        secrets: Arc::new(secrets),
                    }))
                }
            }
        }
        for gone in held.drain(..) {
            let _ = gone.cut.send(true);
        }
        *held = next;
    }

    fn find(&self, key: &str) -> Option<Arc<Live>> {
        self.grants
            .lock()
            .unwrap()
            .iter()
            .find(|l| bool::from(l.grant.access_key_id.as_bytes().ct_eq(key.as_bytes())))
            .cloned()
    }

    /// Serves one connection from the sandbox until it closes. TLS, if
    /// any, is already off `io`.
    pub async fn serve<IO>(self: &Arc<Self>, io: IO)
    where
        IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let me = self.clone();
        let svc = hyper::service::service_fn(move |req| {
            let me = me.clone();
            async move { Ok::<_, std::convert::Infallible>(me.answer(req).await) }
        });
        crate::http_conn::serve(io, svc, false).await;
    }

    async fn answer(&self, req: Request<Incoming>) -> Response<Out> {
        let json = wants_json(&req);
        let auth = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let query = req.uri().query().unwrap_or("").to_owned();
        let presigned = params(query.as_bytes(), "X-Amz-Credential")
            .into_iter()
            .next();
        // Find whose request it is, by the key it names, before anything.
        let named = if let Some(c) = &presigned {
            c.split('/').next().unwrap_or("").to_owned()
        } else {
            auth.split_once("Credential=")
                .map(|(_, r)| r.split('/').next().unwrap_or("").to_owned())
                .unwrap_or_default()
        };
        let Some(live) = self.find(&named) else {
            return error(
                json,
                &refuse(
                    StatusCode::FORBIDDEN,
                    "InvalidClientTokenId",
                    "dine: this request is not signed with the keys dine gave this sandbox",
                ),
            );
        };
        let path = req.uri().path().to_owned();
        let full_path = match req.uri().query() {
            Some(q) => format!("{path}?{q}"),
            None => path.clone(),
        };
        let mut used = Use {
            credential: live.grant.credential.clone(),
            service: String::new(),
            action: format!("{} {path}", req.method()),
            region: String::new(),
            resource: String::new(),
            path: full_path.clone(),
            status: None,
            refused: None,
            at: now(),
        };
        let resp = match self.check(&live, req, presigned.is_some(), &mut used).await {
            Ok(ready)
                if live.grant.key_relay
                    && needs_long_lived_key(&ready.scope.service, &ready.actions) =>
            {
                match self.relay(&live, ready).await {
                    Ok(r) => r,
                    Err(r) => {
                        used.refused = Some(r.message.clone());
                        error(json, &r)
                    }
                }
            }
            Ok(ready) => match forward(&live, ready).await {
                Ok(r) => r,
                Err(e) => error(
                    json,
                    &refuse(
                        StatusCode::BAD_GATEWAY,
                        "ServiceUnavailable",
                        format!("dine could not reach AWS: {e}"),
                    ),
                ),
            },
            Err(r) => {
                used.refused = Some(r.message.clone());
                error(json, &r)
            }
        };
        if used.refused.is_none() {
            used.status = Some(resp.status().as_u16());
        }
        (self.log)(used);
        resp
    }

    /// Hands a checked call the session cannot make to the relay, and
    /// AWS's answer back with the session's keys masked out too.
    async fn relay(&self, live: &Live, r: Ready) -> Result<Response<Out>, Refusal> {
        let unavailable =
            |m: String| refuse(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable", m);
        let Some(relay) = &self.relay else {
            return Err(unavailable(
                "dine: this machine cannot reach the control plane, which signs this call".into(),
            ));
        };
        let ReadBody::Whole(body) = r.body else {
            return Err(refuse(
                StatusCode::PAYLOAD_TOO_LARGE,
                "RequestEntityTooLarge",
                format!(
                    "dine: {} calls over {} MiB are refused",
                    r.scope.service,
                    BUFFERED >> 20
                ),
            ));
        };
        let mut headers = Vec::new();
        for (k, v) in &r.parts.headers {
            if dropped(k) {
                continue;
            }
            let v = v.to_str().map_err(|_| {
                refuse(
                    StatusCode::BAD_REQUEST,
                    "InvalidRequest",
                    "dine: a header is not text",
                )
            })?;
            headers.push((k.as_str().to_owned(), v.to_owned()));
        }
        let req = Relayed {
            credential: live.grant.credential.clone(),
            method: r.parts.method.as_str().to_owned(),
            path_query: r
                .parts
                .uri
                .path_and_query()
                .map_or_else(|| "/".into(), |p| p.as_str().to_owned()),
            headers,
            signed: r.signed,
            payload_hash: r.payload_hash,
            service: r.scope.service,
            region: r.scope.region,
            body: data_encoding::BASE64.encode(&body),
        };
        let a = relay(req)
            .await
            .map_err(|e| unavailable(format!("dine: the control plane did not sign it: {e}")))?;
        answered(a, &live.secrets).map_err(|e| {
            refuse(
                StatusCode::BAD_GATEWAY,
                "ServiceUnavailable",
                format!("dine: {e}"),
            )
        })
    }

    /// Verifies the request's signature with the grant's dummy secret and
    /// checks it against the grant's limits.
    async fn check(
        &self,
        live: &Live,
        req: Request<Incoming>,
        presigned: bool,
        used: &mut Use,
    ) -> Result<Ready, Refusal> {
        let denied = |m: String| refuse(StatusCode::FORBIDDEN, "AccessDenied", m);
        if presigned {
            return Err(denied(
                "dine: presigned URLs are not supported: one made in the sandbox is signed with its dummy key".into(),
            ));
        }
        let auth = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        if auth.starts_with("AWS4-ECDSA-P256-SHA256") {
            return Err(denied(
                "dine: SigV4a (multi-region access points) is not supported".into(),
            ));
        }
        let a = sigv4::parse_authorization(auth).map_err(|e| {
            refuse(
                StatusCode::FORBIDDEN,
                "IncompleteSignature",
                format!("dine: {e}"),
            )
        })?;
        used.service.clone_from(&a.scope.service);
        used.region.clone_from(&a.scope.region);
        let bad_sig = || {
            refuse(
                StatusCode::FORBIDDEN,
                "SignatureDoesNotMatch",
                "dine: the signature does not match this sandbox's keys",
            )
        };
        if !a.signed.iter().any(|h| h == "host") {
            return Err(bad_sig());
        }
        let at = req
            .headers()
            .get("x-amz-date")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        match amz_time(&at) {
            Some(t) if (t - now() as i64).abs() <= SKEW && at[..8] == a.scope.date => {}
            _ => {
                return Err(refuse(
                    StatusCode::FORBIDDEN,
                    "RequestTimeTooSkewed",
                    "dine: X-Amz-Date is missing, malformed or more than 15 minutes from now",
                ));
            }
        }
        let payload = match req
            .headers()
            .get("x-amz-content-sha256")
            .map(|v| v.to_str().unwrap_or("?"))
        {
            None => Payload::Hashed,
            Some("UNSIGNED-PAYLOAD") => Payload::Unsigned("UNSIGNED-PAYLOAD"),
            Some("STREAMING-UNSIGNED-PAYLOAD-TRAILER") => {
                Payload::Unsigned("STREAMING-UNSIGNED-PAYLOAD-TRAILER")
            }
            Some(h) if h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()) => {
                Payload::Declared(h.to_ascii_lowercase())
            }
            Some(h) if h.starts_with("STREAMING-") => {
                return Err(denied(format!(
                    "dine: chunk-signed uploads ({h}) are not supported; use unsigned-payload or trailer checksums"
                )));
            }
            Some(h) => {
                return Err(refuse(
                    StatusCode::BAD_REQUEST,
                    "InvalidRequest",
                    format!("dine: x-amz-content-sha256 {h:?} is not one dine understands"),
                ));
            }
        };
        if req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("application/vnd.amazon.eventstream"))
        {
            return Err(denied(
                "dine: event streams are not supported: each frame is signed with the dummy key"
                    .into(),
            ));
        }
        let (parts, body) = req.into_parts();
        let body = read_body(body, BUFFERED)
            .await
            .map_err(|e| refuse(StatusCode::BAD_REQUEST, "IncompleteBody", e))?;
        let payload_hash = match (&payload, &body) {
            (Payload::Declared(h), _) => h.clone(),
            (Payload::Unsigned(s), _) => (*s).to_owned(),
            (Payload::Hashed, ReadBody::Whole(b)) => sigv4::hex_sha256(b),
            (Payload::Hashed, ReadBody::Partial(..)) => {
                return Err(refuse(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "RequestEntityTooLarge",
                    format!(
                        "dine: a body over {} MiB must declare its hash in x-amz-content-sha256",
                        BUFFERED >> 20
                    ),
                ));
            }
        };
        let headers = header_list(&parts.headers);
        let signed: Vec<&str> = a.signed.iter().map(String::as_str).collect();
        let s3 = a.scope.service == "s3";
        let cr = sigv4::canonical_request(
            parts.method.as_str(),
            parts.uri.path(),
            parts.uri.query().unwrap_or(""),
            &headers,
            &signed,
            &payload_hash,
            s3,
        );
        let want = sigv4::signature(
            &live.grant.secret_access_key,
            &a.scope,
            &sigv4::string_to_sign(&at, &a.scope, &cr),
        );
        if !bool::from(want.as_bytes().ct_eq(a.signature.as_bytes())) {
            return Err(bad_sig());
        }
        if let (Payload::Declared(h), ReadBody::Whole(b)) = (&payload, &body)
            && sigv4::hex_sha256(b) != *h
        {
            return Err(bad_sig());
        }

        // Signed by this sandbox. Now what it asks for.
        let service = a.scope.service.clone();
        let (actions, target) = vet(
            &parts,
            &body,
            &service,
            &a.scope.region,
            &live.grant.limits,
            used,
        )?;
        Ok(Ready {
            parts,
            body,
            actions,
            signed: a.signed,
            payload_hash,
            declared: match payload {
                Payload::Declared(h) => Some(h),
                _ => None,
            },
            scope: sigv4::Scope {
                date: a.scope.date,
                region: target.region,
                service,
            },
            host: target.host,
        })
    }
}

/// What a request signed by its sandbox asks for, checked against the
/// grant's `limits` and the calls dine never makes: the action it names
/// and where it goes, or why it is refused. The proxy checks every
/// request with it, and the control plane checks a relayed one again.
fn vet(
    parts: &hyper::http::request::Parts,
    body: &ReadBody,
    service: &str,
    region: &str,
    limits: &Limits,
    used: &mut Use,
) -> Result<(Vec<String>, Target), Refusal> {
    let denied = |m: String| refuse(StatusCode::FORBIDDEN, "AccessDenied", m);
    let s3 = service == "s3";
    let service = service.to_owned();
    let path = parts.uri.path().to_owned();
    let query = parts.uri.query().unwrap_or("").to_owned();
    let form = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.get(..33)
                .is_some_and(|t| t.eq_ignore_ascii_case("application/x-www-form-urlencoded"))
        });
    // Each service's call is named the way AWS reads it (`Protocol`).
    let proto = protocol(&service);
    let rest = proto == Protocol::Rest || (proto == Protocol::Unknown && path != "/");
    let targets: Vec<String> = parts
        .headers
        .get_all("x-amz-target")
        .iter()
        .map(|t| {
            let t = t.to_str().unwrap_or("");
            t.rsplit('.').next().unwrap_or(t).to_owned()
        })
        .collect();
    let mut named = params(query.as_bytes(), "Action");
    match &body {
        // AWS's query parser reads a body's Action whatever its
        // content type says, so the check does too.
        ReadBody::Whole(b) if !rest => named.extend(params(b, "Action")),
        ReadBody::Partial(..) if form || !rest => {
            return Err(refuse(
                StatusCode::PAYLOAD_TOO_LARGE,
                "RequestEntityTooLarge",
                format!(
                    "dine: {service} bodies over {} MiB are refused",
                    BUFFERED >> 20
                ),
            ));
        }
        _ => {}
    }
    if rest && !(targets.is_empty() && named.is_empty()) {
        return Err(denied(format!(
            "dine: {service} calls are named by method and path, and AWS does not read the X-Amz-Target or Action this request also names one by"
        )));
    }
    if targets.len() > 1 || (!targets.is_empty() && !named.is_empty()) {
        return Err(denied(
            "dine: the request names its action more than one way (X-Amz-Target and Action, or two X-Amz-Targets)".into(),
        ));
    }
    let mut actions = targets;
    actions.extend(named);
    actions.sort();
    actions.dedup();
    if actions.len() > 1 {
        return Err(denied(format!(
            "dine: the request names more than one action ({})",
            actions.join(", ")
        )));
    }
    let by_path = if rest {
        rest_action(&service, &parts.method, &path, &query, &parts.headers)
    } else {
        None
    };
    // What the call is named, if dine can tell.
    let action = actions.first().cloned().or(by_path).unwrap_or_default();
    if !action.is_empty() {
        used.action.clone_from(&action);
    }
    used.resource = path.trim_start_matches('/').to_owned();
    if !s3 && path == "/" {
        used.resource.clear();
    }
    let l = limits;
    if !l.services.is_empty() && !l.services.iter().any(|s| s.eq_ignore_ascii_case(&service)) {
        return Err(denied(format!(
            "dine: {service} is not a service this agent may use (allowed: {})",
            l.services.join(", ")
        )));
    }
    if !l.regions.is_empty() && !global(&service) && !l.regions.iter().any(|r| r == region) {
        return Err(denied(format!(
            "dine: region {} is not one this agent may use (allowed: {})",
            region,
            l.regions.join(", ")
        )));
    }
    if !l.actions.is_empty() {
        let full = format!("{service}:{action}");
        if action.is_empty() || !l.actions.iter().any(|p| action_matches(p, &full)) {
            return Err(denied(format!(
                "dine: {full} is not an action this agent may use (allowed: {})",
                l.actions.join(", ")
            )));
        }
    }
    if s3 && !params(query.as_bytes(), "session").is_empty() {
        return Err(denied(
            "dine: S3 Express sessions would hand a credential to the sandbox; dine does not support them".into(),
        ));
    }
    let decrypts = service == "ssm"
        && match &body {
            // A body dine cannot read could ask for anything.
            ReadBody::Whole(b) => match serde_json::from_slice::<serde_json::Value>(b) {
                Ok(v) => !matches!(
                    v.get("WithDecryption"),
                    None | Some(serde_json::Value::Bool(false))
                ),
                Err(_) => true,
            },
            _ => true,
        };
    if let Some(why) = hands_back_credentials(&service, &actions, &path, decrypts) {
        return Err(denied(format!("dine: {why}")));
    }
    let mut pairs: Vec<(String, String)> = form_urlencoded::parse(query.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if let ReadBody::Whole(b) = &body
        && proto != Protocol::Rest
    {
        pairs.extend(form_urlencoded::parse(b).map(|(k, v)| (k.into_owned(), v.into_owned())));
    }
    let fields = Fields {
        pairs,
        body: match &body {
            ReadBody::Whole(b) => Some(b.as_ref()),
            ReadBody::Partial(..) => None,
        },
    };
    let asked = Asked {
        service: &service,
        action: &action,
        method: &parts.method,
        path: &path,
        query: &query,
        headers: &parts.headers,
        fields: &fields,
    };
    if let Some((name, why)) = runs_code_or_changes_trust(&asked) {
        // The owner's opt-in: the account's action list names this one
        // call itself, not by a wildcard.
        let named = l
            .actions
            .iter()
            .any(|p| !p.contains('*') && p.eq_ignore_ascii_case(&name));
        if !named || action.is_empty() {
            return Err(denied(format!("dine: {why}")));
        }
    }
    let target = target(&service, region).map_err(|e| {
        refuse(
            StatusCode::BAD_REQUEST,
            "InvalidRequest",
            format!("dine: {e}"),
        )
    })?;
    Ok((actions, target))
}

/// A request that passed every check, ready to sign and send.
struct Ready {
    parts: hyper::http::request::Parts,
    body: ReadBody,
    /// The action it names, if any.
    actions: Vec<String>,
    /// The headers the sandbox signed.
    signed: Vec<String>,
    payload_hash: String,
    /// A body hash to check as the body streams, when it was too big to
    /// check first.
    declared: Option<String>,
    scope: sigv4::Scope,
    host: String,
}

enum ReadBody {
    Whole(Bytes),
    /// The first `BUFFERED` bytes and the rest, still unread.
    Partial(Bytes, Incoming),
}

async fn read_body(mut body: Incoming, cap: usize) -> Result<ReadBody, String> {
    let mut buf = Vec::new();
    while let Some(f) = body.frame().await {
        let f = f.map_err(|e| format!("dine: reading the body: {e}"))?;
        if let Ok(d) = f.into_data() {
            buf.extend_from_slice(&d);
            if buf.len() > cap {
                return Ok(ReadBody::Partial(buf.into(), body));
            }
        }
    }
    Ok(ReadBody::Whole(buf.into()))
}

fn header_list(h: &HeaderMap) -> Vec<(String, String)> {
    h.iter()
        .map(|(k, v)| {
            (
                k.as_str().to_owned(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect()
}

fn amz_time(s: &str) -> Option<i64> {
    let dt = jiff::civil::DateTime::strptime("%Y%m%dT%H%M%SZ", s).ok()?;
    Some(
        dt.to_zoned(jiff::tz::TimeZone::UTC)
            .ok()?
            .timestamp()
            .as_second(),
    )
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Whether `req` speaks one of AWS's JSON protocols.
fn wants_json<B>(req: &Request<B>) -> bool {
    req.headers().contains_key("x-amz-target")
        || req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("json"))
}

/// What a sandbox's call gets while its AWS accounts cannot be served:
/// an AWS error the CLI prints.
pub fn unavailable<B>(req: &Request<B>, message: &str) -> Response<Out> {
    error(
        wants_json(req),
        &refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "ServiceUnavailable",
            message,
        ),
    )
}

/// An AWS-style error: JSON for JSON protocols, else the XML the query
/// protocol and S3 both parse.
fn error(json: bool, r: &Refusal) -> Response<Out> {
    let (ctype, body) = if json {
        (
            "application/x-amz-json-1.1",
            serde_json::json!({ "__type": r.code, "message": r.message }).to_string(),
        )
    } else {
        (
            "text/xml",
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ErrorResponse><Error><Type>Sender</Type><Code>{}</Code><Message>{}</Message></Error><RequestId>dine</RequestId></ErrorResponse>",
                r.code,
                xml_escape(&r.message)
            ),
        )
    };
    Response::builder()
        .status(r.status)
        .header(header::CONTENT_TYPE, ctype)
        .header("x-amzn-errortype", r.code)
        .body(
            http_body_util::Full::new(Bytes::from(body))
                .map_err(|e| match e {})
                .boxed_unsync(),
        )
        .expect("a valid response")
}

fn tls_config(ca: Option<&str>) -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    match ca {
        Some(pem) => {
            for c in CertificateDer::pem_slice_iter(pem.as_bytes()) {
                let c = c.map_err(|e| format!("the endpoint's CA is not PEM: {e}"))?;
                roots
                    .add(c)
                    .map_err(|e| format!("the endpoint's CA is not a certificate: {e}"))?;
            }
        }
        None => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
    }
    let mut cfg = rustls::ClientConfig::builder_with_provider(dine_tls::provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

/// Headers that never go upstream: the sandbox's signature and date (new
/// ones are made), any token it sent, and this hop's own.
fn dropped(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "authorization"
            | "host"
            | "x-amz-date"
            | "x-amz-security-token"
            | "expect"
            | "accept-encoding"
            | "connection"
            | "keep-alive"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    ) || name.as_str().starts_with("proxy-")
}

async fn forward(live: &Live, r: Ready) -> Result<Response<Out>, String> {
    let s3 = r.scope.service == "s3";
    let tls = live.tls.clone()?;
    let (scheme_host, port) = match &live.grant.endpoint {
        Some(e) => {
            let u: Uri = e
                .url
                .parse()
                .map_err(|e| format!("the endpoint is not valid: {e}"))?;
            if u.scheme_str() != Some("https") {
                return Err("the endpoint must be an https:// address".into());
            }
            let h = u.host().ok_or("the endpoint has no host")?.to_owned();
            (h, u.port_u16())
        }
        None => (r.host.clone(), None),
    };
    let authority = match port {
        Some(p) => format!("{scheme_host}:{p}"),
        None => scheme_host.clone(),
    };
    let path_query = r
        .parts
        .uri
        .path_and_query()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_else(|| "/".into());
    let mut headers = HeaderMap::new();
    for (k, v) in &r.parts.headers {
        if !dropped(k) {
            headers.append(k.clone(), v.clone());
        }
    }
    let at = jiff::Timestamp::now()
        .strftime("%Y%m%dT%H%M%SZ")
        .to_string();
    let scope = sigv4::Scope {
        date: at[..8].to_owned(),
        ..r.scope
    };
    let hv = |s: &str| HeaderValue::from_str(s).map_err(|_| "a header is not valid".to_string());
    headers.insert(header::HOST, hv(&authority)?);
    headers.insert("x-amz-date", hv(&at)?);
    headers.insert(header::ACCEPT_ENCODING, hv("identity")?);
    let real = &live.grant.real;
    if let Some(t) = &real.session_token {
        headers.insert("x-amz-security-token", hv(t)?);
    }
    let mut signed: Vec<String> = r
        .signed
        .iter()
        .filter(|n| headers.contains_key(n.as_str()))
        .cloned()
        .collect();
    signed.extend(["host".into(), "x-amz-date".into()]);
    if real.session_token.is_some() {
        signed.push("x-amz-security-token".into());
    }
    let refs: Vec<&str> = signed.iter().map(String::as_str).collect();
    let cr = sigv4::canonical_request(
        r.parts.method.as_str(),
        r.parts.uri.path(),
        r.parts.uri.query().unwrap_or(""),
        &header_list(&headers),
        &refs,
        &r.payload_hash,
        scope.service == "s3",
    );
    let sig = sigv4::signature(
        &real.secret_access_key,
        &scope,
        &sigv4::string_to_sign(&at, &scope, &cr),
    );
    let mut names: Vec<&str> = refs.clone();
    names.sort();
    names.dedup();
    headers.insert(
        header::AUTHORIZATION,
        hv(&format!(
            "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={sig}",
            real.access_key_id,
            scope.path(),
            names.join(";")
        ))?,
    );
    let body: Out = match r.body {
        ReadBody::Whole(b) => http_body_util::Full::new(b)
            .map_err(|e| match e {})
            .boxed_unsync(),
        ReadBody::Partial(first, rest) => Checked {
            first: Some(first),
            rest,
            hash: r.declared.map(|h| (Sha256::new(), h)),
        }
        .boxed_unsync(),
    };
    let mut up = Request::builder()
        .method(r.parts.method)
        .uri(path_query.parse::<Uri>().map_err(|e| e.to_string())?);
    *up.headers_mut().expect("builder") = headers;
    let up = up.body(body).map_err(|e| e.to_string())?;

    let host = scheme_host.trim_matches(['[', ']']).to_owned();
    let tcp = tokio::time::timeout(
        CONNECT,
        tokio::net::TcpStream::connect((host.as_str(), port.unwrap_or(443))),
    )
    .await
    .map_err(|_| "connecting timed out".to_string())?
    .map_err(|e| e.to_string())?;
    let name = ServerName::try_from(host).map_err(|e| format!("{e}"))?;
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
            _ = conn => {}
            _ = cut => {}
        }
    });
    let resp = send.send_request(up).await.map_err(|e| e.to_string())?;
    let (mut parts, body) = resp.into_parts();
    for n in ["keep-alive", "transfer-encoding", "connection"] {
        parts.headers.remove(n);
    }
    for v in parts.headers.values_mut() {
        let mut b = v.as_bytes().to_vec();
        if mask(&mut b, &live.secrets) {
            *v = HeaderValue::from_bytes(&b).map_err(|e| e.to_string())?;
        }
    }
    let keep = live.secrets.iter().map(Vec::len).max().unwrap_or(1) - 1;
    let scrubbed = Scrub::new(
        body,
        live.secrets.clone(),
        keep,
        Some(live.cut()),
        "dine revoked this AWS account",
    );
    // An S3 object is the bucket's data, streamed as it is. Any other
    // answer is an API's, read whole so a credential in it (another role's
    // keys a command printed, a key pair) is masked wherever it falls.
    if s3 {
        return Ok(Response::from_parts(parts, scrubbed.boxed_unsync()));
    }
    let mut whole = http_body_util::Limited::new(scrubbed, MAX_ANSWER)
        .collect()
        .await
        .map_err(|e| format!("reading AWS's answer: {e}"))?
        .to_bytes()
        .to_vec();
    crate::scrub::mask_credentials(&mut whole);
    parts.headers.remove(header::CONTENT_LENGTH);
    Ok(Response::from_parts(
        parts,
        http_body_util::Full::new(Bytes::from(whole))
            .map_err(|e| match e {})
            .boxed_unsync(),
    ))
}

/// The most of an answer other than an S3 object dine reads to mask
/// credentials in it.
const MAX_ANSWER: usize = 32 << 20;

/// On the control plane: signs a call a worker's (or this machine's)
/// proxy relayed with the account's long-lived key `key`, after checking it
/// again against `limits` and the calls dine never makes, and only if a
/// session could not make it. The key and its id are masked out of the
/// answer.
pub async fn sign_with_key(
    key: &Credentials,
    endpoint: Option<Endpoint>,
    limits: &Limits,
    r: Relayed,
) -> Result<Answered, String> {
    let body = data_encoding::BASE64
        .decode(r.body.as_bytes())
        .map_err(|_| "the body is not base64".to_string())?;
    if body.len() > BUFFERED {
        return Err("the body is too big".into());
    }
    if r.payload_hash != sigv4::hex_sha256(&body) && r.payload_hash != "UNSIGNED-PAYLOAD" {
        return Err("the body does not match its hash".into());
    }
    let mut up = Request::builder()
        .method(r.method.as_str())
        .uri(r.path_query.as_str());
    for (k, v) in &r.headers {
        up = up.header(k.as_str(), v.as_str());
    }
    let (parts, ()) = up.body(()).map_err(|e| e.to_string())?.into_parts();
    let body = ReadBody::Whole(Bytes::from(body));
    let mut used = Use {
        credential: r.credential.clone(),
        service: r.service.clone(),
        action: String::new(),
        region: r.region.clone(),
        resource: String::new(),
        path: r.path_query.clone(),
        status: None,
        refused: None,
        at: now(),
    };
    let (actions, target) =
        vet(&parts, &body, &r.service, &r.region, limits, &mut used).map_err(|e| e.message)?;
    if !needs_long_lived_key(&r.service, &actions) {
        return Err(format!(
            "{}:{} works with the account's session; the long-lived key signs only what it cannot",
            r.service,
            actions.first().map_or("?", String::as_str)
        ));
    }
    let secrets = [&key.access_key_id, &key.secret_access_key]
        .into_iter()
        .filter(|s| !s.is_empty())
        .map(|s| s.as_bytes().to_vec())
        .collect();
    let live = Live {
        tls: tls_config(endpoint.as_ref().and_then(|e| e.ca.as_deref())),
        grant: Grant {
            credential: r.credential,
            access_key_id: String::new(),
            secret_access_key: String::new(),
            real: Credentials {
                session_token: None,
                ..key.clone()
            },
            limits: limits.clone(),
            endpoint,
            key_relay: false,
        },
        cut: tokio::sync::watch::channel(false).0,
        secrets: Arc::new(secrets),
    };
    let ready = Ready {
        parts,
        body,
        actions,
        signed: r.signed,
        payload_hash: r.payload_hash,
        declared: None,
        scope: sigv4::Scope {
            date: String::new(),
            region: target.region,
            service: r.service,
        },
        host: target.host,
    };
    let resp = forward(&live, ready).await?;
    let status = resp.status().as_u16();
    let headers = resp
        .headers()
        .iter()
        .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
        .collect();
    let mut from = resp.into_body();
    let mut body = Vec::new();
    while let Some(f) = from.frame().await {
        let f = f.map_err(|e| format!("reading AWS's answer: {e}"))?;
        if let Some(d) = f.data_ref() {
            body.extend_from_slice(d);
            if body.len() > RELAYED_MAX {
                return Err(format!("AWS's answer is over {} MiB", RELAYED_MAX >> 20));
            }
        }
    }
    Ok(Answered {
        status,
        headers,
        body: data_encoding::BASE64.encode(&body),
    })
}

/// A relayed call's answer as the sandbox gets it: `secrets` (this
/// machine's session keys) masked out as well.
fn answered(a: Answered, secrets: &[Vec<u8>]) -> Result<Response<Out>, String> {
    let mut body = data_encoding::BASE64
        .decode(a.body.as_bytes())
        .map_err(|_| "the control plane's answer is not base64".to_string())?;
    mask(&mut body, secrets);
    crate::scrub::mask_credentials(&mut body);
    let mut b =
        Response::builder().status(StatusCode::from_u16(a.status).map_err(|e| e.to_string())?);
    for (k, v) in &a.headers {
        if matches!(
            k.as_str(),
            "keep-alive" | "transfer-encoding" | "connection" | "content-length"
        ) {
            continue;
        }
        let mut v = v.as_bytes().to_vec();
        mask(&mut v, secrets);
        b = b.header(
            k.as_str(),
            HeaderValue::from_bytes(&v).map_err(|e| e.to_string())?,
        );
    }
    b.body(
        http_body_util::Full::new(Bytes::from(body))
            .map_err(|e| match e {})
            .boxed_unsync(),
    )
    .map_err(|e| e.to_string())
}

/// A request body too big to check first: streamed upstream, and failed
/// at its end if it does not hash to what was signed. AWS checks the same
/// hash, since the upstream signature carries it.
struct Checked {
    first: Option<Bytes>,
    rest: Incoming,
    hash: Option<(Sha256, String)>,
}

impl Body for Checked {
    type Data = Bytes;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        if let Some(b) = self.first.take() {
            if let Some((h, _)) = &mut self.hash {
                h.update(&b);
            }
            return Poll::Ready(Some(Ok(Frame::data(b))));
        }
        match Pin::new(&mut self.rest).poll_frame(cx) {
            Poll::Ready(Some(Ok(f))) => {
                if let (Some(d), Some((h, _))) = (f.data_ref(), &mut self.hash) {
                    h.update(d);
                }
                Poll::Ready(Some(Ok(f)))
            }
            Poll::Ready(None) => match self.hash.take() {
                Some((h, want)) => {
                    if data_encoding::HEXLOWER.encode(&h.finalize()) == want {
                        Poll::Ready(None)
                    } else {
                        Poll::Ready(Some(Err("the body does not match its signed hash".into())))
                    }
                }
                None => Poll::Ready(None),
            },
            Poll::Ready(Some(Err(e))) => Poll::Ready(Some(Err(Box::new(e)))),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// AWS Signature Version 4 as pure functions: the canonical request, the
/// string to sign and the signature, checked against AWS's test suite.
pub mod sigv4 {
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::{Digest, Sha256};

    /// The credential scope: day, region and service a signature is for.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Scope {
        /// `YYYYMMDD`.
        pub date: String,
        pub region: String,
        pub service: String,
    }

    impl Scope {
        pub fn path(&self) -> String {
            format!(
                "{}/{}/{}/aws4_request",
                self.date, self.region, self.service
            )
        }
    }

    /// An `Authorization: AWS4-HMAC-SHA256 ...` header, taken apart.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Authorization {
        pub access_key_id: String,
        pub scope: Scope,
        /// Lower case, as listed.
        pub signed: Vec<String>,
        pub signature: String,
    }

    pub fn parse_authorization(v: &str) -> Result<Authorization, String> {
        let rest = v
            .strip_prefix("AWS4-HMAC-SHA256 ")
            .ok_or("the request is not signed with AWS Signature Version 4")?;
        let (mut cred, mut signed, mut sig) = (None, None, None);
        for part in rest.split(',') {
            let (k, v) = part
                .trim()
                .split_once('=')
                .ok_or("the Authorization header is malformed")?;
            match k {
                "Credential" => cred = Some(v),
                "SignedHeaders" => {
                    signed = Some(v.split(';').map(|s| s.to_ascii_lowercase()).collect())
                }
                "Signature" => sig = Some(v.to_owned()),
                _ => {}
            }
        }
        let missing = "the Authorization header is missing Credential, SignedHeaders or Signature";
        let cred: Vec<&str> = cred.ok_or(missing)?.split('/').collect();
        let [key, date, region, service, "aws4_request"] = cred[..] else {
            return Err("the credential scope is malformed".into());
        };
        Ok(Authorization {
            access_key_id: key.to_owned(),
            scope: Scope {
                date: date.to_owned(),
                region: region.to_owned(),
                service: service.to_owned(),
            },
            signed: signed.ok_or(missing)?,
            signature: sig.ok_or(missing)?,
        })
    }

    pub fn hex_sha256(b: &[u8]) -> String {
        data_encoding::HEXLOWER.encode(&Sha256::digest(b))
    }

    fn hmac(key: &[u8], msg: &[u8]) -> Vec<u8> {
        let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("any key length");
        m.update(msg);
        m.finalize().into_bytes().to_vec()
    }

    fn unreserved(b: u8) -> bool {
        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
    }

    /// Percent-encodes every byte but the unreserved ones (and `/` when
    /// `slash` is kept), upper-case hex, as SigV4 wants.
    fn encode(s: &[u8], slash: bool) -> String {
        let mut out = String::with_capacity(s.len());
        for &b in s {
            if unreserved(b) || (slash && b == b'/') {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }

    pub(crate) fn decode(s: &str) -> Vec<u8> {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%'
                && i + 2 < b.len()
                && let Some(v) = std::str::from_utf8(&b[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(v);
                i += 3;
                continue;
            }
            out.push(b[i]);
            i += 1;
        }
        out
    }

    /// The canonical URI of a path as it was sent (already percent-encoded).
    /// S3 signs the path as it is; every other service signs it with dot
    /// segments removed and encoded once more, as the AWS SDKs do.
    pub fn canonical_uri(path: &str, s3: bool) -> String {
        if path.is_empty() {
            return "/".into();
        }
        if s3 {
            return path.to_owned();
        }
        let mut segs: Vec<&str> = Vec::new();
        for s in path.split('/').skip(1) {
            match s {
                "." => {}
                ".." => {
                    segs.pop();
                }
                s => segs.push(s),
            }
        }
        let mut norm = format!("/{}", segs.join("/"));
        if path.ends_with('/') && !norm.ends_with('/') {
            norm.push('/');
        }
        encode(norm.as_bytes(), true)
    }

    /// The query's pairs, decoded, encoded the SigV4 way and sorted.
    pub fn canonical_query(query: &str) -> String {
        let mut pairs: Vec<(String, String)> = query
            .split('&')
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (k, v) = p.split_once('=').unwrap_or((p, ""));
                (encode(&decode(k), false), encode(&decode(v), false))
            })
            .collect();
        pairs.sort();
        pairs
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&")
    }

    /// The canonical request. `headers` are the request's, any case;
    /// `signed` names the ones signed; `payload` is the hex SHA-256 of the
    /// body or a literal such as `UNSIGNED-PAYLOAD`.
    pub fn canonical_request(
        method: &str,
        path: &str,
        query: &str,
        headers: &[(String, String)],
        signed: &[&str],
        payload: &str,
        s3: bool,
    ) -> String {
        let mut names: Vec<String> = signed.iter().map(|s| s.to_ascii_lowercase()).collect();
        names.sort();
        names.dedup();
        let mut canon = String::new();
        for n in &names {
            let vals: Vec<String> = headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case(n))
                .map(|(_, v)| v.split_whitespace().collect::<Vec<_>>().join(" "))
                .collect();
            canon.push_str(&format!("{n}:{}\n", vals.join(",")));
        }
        format!(
            "{}\n{}\n{}\n{canon}\n{}\n{payload}",
            method.to_ascii_uppercase(),
            canonical_uri(path, s3),
            canonical_query(query),
            names.join(";"),
        )
    }

    /// `at` is the request's `X-Amz-Date`, `YYYYMMDDTHHMMSSZ`.
    pub fn string_to_sign(at: &str, scope: &Scope, canonical_request: &str) -> String {
        format!(
            "AWS4-HMAC-SHA256\n{at}\n{}\n{}",
            scope.path(),
            hex_sha256(canonical_request.as_bytes())
        )
    }

    pub fn signature(secret: &str, scope: &Scope, string_to_sign: &str) -> String {
        let k = hmac(format!("AWS4{secret}").as_bytes(), scope.date.as_bytes());
        let k = hmac(&k, scope.region.as_bytes());
        let k = hmac(&k, scope.service.as_bytes());
        let k = hmac(&k, b"aws4_request");
        data_encoding::HEXLOWER.encode(&hmac(&k, string_to_sign.as_bytes()))
    }
}
