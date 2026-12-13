//! Connect AWS in one click, through IAM Roles Anywhere
//! (`crate::rolesanywhere`), on the control plane. No access key is made,
//! and nothing is copied or pasted:
//!
//! 1. Connect AWS: the control plane makes its certificate and a one-time
//!    code and answers with the CloudFormation quick-create link, every
//!    parameter filled in, for dine's template hosted in S3. A fleet that
//!    hosts none gets the template itself, the parameters as its defaults,
//!    to upload on the console's Create stack page.
//! 2. The owner signs in to AWS, ticks the IAM acknowledgement, creates.
//! 3. The stack's reporter calls the fleet's public connect callback
//!    (`crate::connect_callback`, its own process on the relay's host) with
//!    the code and the trust anchor, profile and role it made. The control
//!    plane takes a code it issued, once, within an hour, asks AWS for a
//!    session with its certificate (again for a while, as IAM takes time to
//!    trust a new role), and keeps the account.

use super::{Daemon, now};
use crate::authz::Principal;
use crate::rolesanywhere::{Keys, Session};
use crate::vault::{CloudState, Credential};
use dine_proto::Response;
use dine_proto::cloud::{CloudSpec, RolesAnywhere};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;

/// Connections begun, sealed among the control plane's secrets, so a dined
/// restart while the stack is made loses nothing.
const PENDING: &str = "aws-connect-pending";
/// Where dine's template is hosted.
const TEMPLATE_URL: &str = "aws-template-url";
/// Where the public connect callback is, and its pin.
const CALLBACK: &str = "connect-callback";
/// How long a code is good for: a stack takes minutes.
const CODE_SECS: u64 = 3600;
/// The most connections waiting at once; the oldest goes first.
const MAX_PENDING: usize = 8;
/// How long AWS may refuse a session for a stack's new role before the
/// connection fails: IAM takes a while to trust a role it just made.
const VERIFY_SECS: u64 = 90;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Pending {
    id: String,
    /// SHA-256 of the code, hex: the code itself is kept nowhere.
    code: String,
    keys: Keys,
    region: String,
    started: u64,
    /// The person's own prefix for the account's name.
    prefix: String,
    /// `waiting`, `verifying`, `connected` or `failed`.
    state: String,
    /// What the stack reported, kept from `verifying` on so a restart
    /// can check the session again.
    #[serde(default)]
    session: Option<Session>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    credential: Option<String>,
}

/// Where dine's template is hosted, and the SHA-256 of what was there.
#[derive(serde::Serialize, serde::Deserialize)]
struct Hosted {
    url: String,
    sha256: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Registered {
    url: String,
    pin: String,
    /// The machine that serves it, by key: the first to say where it is.
    /// Only it may move it after; `None` from an older dine, or here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    machine: Option<String>,
}

fn region_ok(r: &str) -> bool {
    !r.is_empty()
        && r.len() <= 32
        && r.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `bytes` random bytes, base64url: an id, a code or a state.
pub(super) fn random_b64(bytes: usize) -> anyhow::Result<String> {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(data_encoding::BASE64URL_NOPAD.encode(&b))
}

/// SHA-256 of `code`, hex: what is kept of a one-time code.
pub(super) fn hashed(code: &str) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(code.as_bytes()))
}

/// An S3 address CloudFormation takes as `templateURL` (or, for tests, a
/// stand-in on this machine).
fn s3_url(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else {
        return false;
    };
    let host = u.host_str().unwrap_or_default();
    match u.scheme() {
        "https" => {
            (host.ends_with(".amazonaws.com")
                && (host.starts_with("s3.") || host.contains(".s3.") || host.contains(".s3-")))
                || host == "s3.amazonaws.com"
        }
        "http" => host == "127.0.0.1",
        _ => false,
    }
}

impl Daemon {
    fn aws_db(&self) -> anyhow::Result<&Arc<crate::state::Db>> {
        self.db
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("cloud accounts are kept on the fleet's control plane"))
    }

    fn pending(&self) -> anyhow::Result<Vec<Pending>> {
        Ok(self
            .aws_db()?
            .secret_get(PENDING)?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default())
    }

    fn set_pending(&self, list: &[Pending]) -> anyhow::Result<()> {
        self.aws_db()?
            .secret_put(PENDING, &serde_json::to_string(list)?)?;
        Ok(())
    }

    /// `Request::AwsTemplateSet`: kept only when the hosted file is
    /// exactly dine's template, so a link never points at anything else.
    pub(super) async fn aws_template_set(&self, url: &str) -> anyhow::Result<Response> {
        if !s3_url(url) {
            anyhow::bail!(
                "{url:?} is not an S3 address (https://BUCKET.s3.REGION.amazonaws.com/KEY): CloudFormation's quick-create links take templates from S3 only"
            );
        }
        let got = self
            .oauth_http
            .get(url)
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("{url} could not be reached"))?;
        if !got.status().is_success() {
            anyhow::bail!(
                "{url} answered HTTP {}: is it public?",
                got.status().as_u16()
            );
        }
        let body = crate::avatar::capped(got, 256 * 1024)
            .await
            .ok_or_else(|| anyhow::anyhow!("{url} answered something too large"))?;
        if body != crate::rolesanywhere::TEMPLATE.as_bytes() {
            anyhow::bail!(
                "{url} is not dine's template (crates/dine/src/rolesanywhere/dine-aws.yaml of this dine): upload it again with scripts/publish-aws-template.sh"
            );
        }
        let hosted = Hosted {
            url: url.to_owned(),
            sha256: hashed(crate::rolesanywhere::TEMPLATE),
        };
        self.aws_db()?
            .secret_put(TEMPLATE_URL, &serde_json::to_string(&hosted)?)?;
        Ok(Response::Ok)
    }

    /// The public callback's address and pin, as the machine serving it
    /// last said (`Request::CpCallbackRegister`).
    pub(super) fn callback_register(
        &self,
        url: &str,
        pin: &str,
        from: Option<String>,
    ) -> anyhow::Result<Response> {
        let ok = url.starts_with("https://")
            && url.len() <= 300
            && pin.len() == 64
            && pin.bytes().all(|b| b.is_ascii_hexdigit());
        if !ok {
            anyhow::bail!("not a callback address and certificate pin");
        }
        // Another machine than the one that serves the callback cannot move it
        // to an address of its own.
        let db = self.aws_db()?;
        let held: Option<Registered> = db
            .secret_get(CALLBACK)?
            .and_then(|s| serde_json::from_str(&s).ok());
        if let (
            Some(Registered {
                machine: Some(m), ..
            }),
            Some(f),
        ) = (&held, &from)
            && m != f
        {
            anyhow::bail!("another machine serves the connect callback");
        }
        let r = Registered {
            url: url.to_owned(),
            pin: pin.to_ascii_lowercase(),
            machine: from.or(held.and_then(|h| h.machine)),
        };
        self.aws_db()?
            .secret_put(CALLBACK, &serde_json::to_string(&r)?)?;
        Ok(Response::Ok)
    }

    /// `Request::AwsConnectBegin`.
    pub(super) fn aws_connect_begin(
        &self,
        region: &str,
        policies: &[String],
        p: &Principal,
    ) -> anyhow::Result<Response> {
        if !region_ok(region) {
            anyhow::bail!("{region:?} is not an AWS region, such as eu-west-1");
        }
        if policies.is_empty() {
            anyhow::bail!("pick what agents may do: at least one managed policy");
        }
        if let Some(p) = policies.iter().find(|p| {
            !p.starts_with("arn:aws")
                || !p.contains(":policy/")
                || p.contains(char::is_whitespace)
                || p.contains(',')
        }) {
            anyhow::bail!(
                "{p:?} is not a managed policy ARN (arn:aws:iam::aws:policy/ReadOnlyAccess)"
            );
        }
        let db = self.aws_db()?;
        // Quick-create where this dine's template is hosted as it is now;
        // else the same template, filled in, to upload on the console.
        let hosted = db
            .secret_get(TEMPLATE_URL)?
            .and_then(|s| serde_json::from_str::<Hosted>(&s).ok())
            .filter(|h| h.sha256 == hashed(crate::rolesanywhere::TEMPLATE));
        let callback: Registered = db
            .secret_get(CALLBACK)?
            .and_then(|s| serde_json::from_str(&s).ok())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Connect AWS needs the fleet's public connect callback, which runs on the fleet relay's host (docs/relay.md); none has registered yet"
                )
            })?;
        let mut tail = [0u8; 3];
        getrandom::fill(&mut tail).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
        let short = data_encoding::HEXLOWER.encode(&tail);
        let cn = format!("dine-{short}");
        let keys = Keys::new(&cn, now())?;
        let code = random_b64(32)?;
        let id = random_b64(12)?;
        let q = crate::rolesanywhere::QuickCreate {
            template_url: hosted.as_ref().map(|h| h.url.as_str()).unwrap_or_default(),
            region,
            stack: &cn,
            keys: &keys,
            code: &code,
            callback_url: &callback.url,
            callback_pin: &callback.pin,
            policies,
        };
        let reply = match &hosted {
            Some(_) => Response::AwsConnectStart {
                id: id.clone(),
                url: crate::rolesanywhere::quick_create_url(&q),
            },
            None => Response::AwsConnectUpload {
                id: id.clone(),
                template: crate::rolesanywhere::upload_template(&q),
                console_url: crate::rolesanywhere::create_stack_url(region),
            },
        };
        let prefix = self
            .scope_of(p)
            .stored_name("")
            .map_err(anyhow::Error::msg)?;
        let mut list = self.pending()?;
        // A finished one is kept a while so its card can say how it went.
        list.retain(|x| now() < x.started + 2 * CODE_SECS);
        while list.len() >= MAX_PENDING {
            list.remove(0);
        }
        list.push(Pending {
            id: id.clone(),
            code: hashed(&code),
            keys,
            region: region.to_owned(),
            started: now(),
            prefix,
            state: "waiting".into(),
            message: None,
            credential: None,
            session: None,
        });
        self.set_pending(&list)?;
        tracing::info!(region, stack = %cn, upload = hosted.is_none(), "aws connect begin");
        Ok(reply)
    }

    /// `Request::AwsConnectStatus`.
    pub(super) fn aws_connect_status(&self, id: &str, p: &Principal) -> anyhow::Result<Response> {
        let x = self
            .pending()?
            .into_iter()
            .find(|x| x.id == id)
            .ok_or_else(|| anyhow::anyhow!("no Connect AWS {id}: start again"))?;
        let scope = self.scope_of(p);
        let credential = match &x.credential {
            Some(name) => self
                .vault
                .list()?
                .into_iter()
                .find(|c| &c.name == name)
                .map(|c| Box::new(self.cred_info(c, &scope))),
            None => None,
        };
        let state = match (x.state.as_str(), now() >= x.started + CODE_SECS) {
            ("waiting", true) => {
                return Ok(Response::AwsConnectState {
                    state: "failed".into(),
                    message: Some("the stack did not report back within an hour: check it in CloudFormation, delete it, and connect again".into()),
                    credential: None,
                });
            }
            ("verifying", _) => {
                return Ok(Response::AwsConnectState {
                    state: "waiting".into(),
                    message: Some(
                        "The stack reported back; checking that AWS gives dine a session".into(),
                    ),
                    credential: None,
                });
            }
            (s, _) => s.to_owned(),
        };
        Ok(Response::AwsConnectState {
            state,
            message: x.message,
            credential,
        })
    }

    /// `Request::CpAwsCallback`, on the control plane: a stack's report.
    /// Refused unless `code` is one dine issued less than an hour ago and
    /// not used yet. The session is checked in the background, as AWS may
    /// take a minute to trust the stack's new role.
    pub(super) fn aws_callback(
        self: &Arc<Self>,
        code: &str,
        trust_anchor_arn: &str,
        profile_arn: &str,
        role_arn: &str,
    ) -> anyhow::Result<Response> {
        let refused = || anyhow::anyhow!("not a code this fleet issued, or used already");
        let h = hashed(code);
        let mut list = self.pending()?;
        let x = list
            .iter_mut()
            .find(|x| {
                x.state == "waiting"
                    && now() < x.started + CODE_SECS
                    && subtle::ConstantTimeEq::ct_eq(x.code.as_bytes(), h.as_bytes()).into()
            })
            .ok_or_else(refused)?;
        let session = Session::from_arns(trust_anchor_arn, profile_arn, role_arn)
            .map_err(anyhow::Error::msg)?;
        if session.region != x.region {
            anyhow::bail!("the stack is not in the region its link named");
        }
        // Used up now, whatever AWS says next.
        x.state = "verifying".into();
        x.session = Some(session.clone());
        let x = x.clone();
        self.set_pending(&list)?;
        tracing::info!(id = %x.id, "aws connect: the stack reported back");
        let d = self.clone();
        tokio::spawn(async move { d.aws_verify(x, session).await });
        Ok(Response::Ok)
    }

    /// On the control plane at startup: every connection a restart left
    /// `verifying` is checked again, so none is left checking forever.
    pub(super) fn aws_connect_resume(self: Arc<Self>) {
        if self.db.is_none() {
            return;
        }
        let mut list = match self.pending() {
            Ok(l) => l,
            Err(e) => return tracing::error!("reading Connect AWS: {e:#}"),
        };
        let mut changed = false;
        for x in list.iter_mut().filter(|x| x.state == "verifying") {
            match x.session.clone() {
                Some(session) => {
                    tracing::info!(id = %x.id, "aws connect: checking the session again after a restart");
                    let d = self.clone();
                    let x = x.clone();
                    tokio::spawn(async move { d.aws_verify(x, session).await });
                }
                // Reported before dine kept what the stack said.
                None => {
                    x.state = "failed".into();
                    x.message = Some("dine restarted while checking the stack's session: delete the stack in CloudFormation and connect again".into());
                    changed = true;
                }
            }
        }
        if changed && let Err(e) = self.set_pending(&list) {
            tracing::error!("recording how Connect AWS went: {e:#}");
        }
    }

    /// Asks AWS for a session with the certificate until it gives one or
    /// `VERIFY_SECS` pass, then keeps the account or says why not.
    async fn aws_verify(self: Arc<Self>, x: Pending, session: Session) {
        let limit = std::env::var("DINE_AWS_VERIFY_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(VERIFY_SECS);
        let until = now() + limit;
        let outcome = loop {
            match crate::rolesanywhere::mint(&self.oauth_http, &session, &x.keys, now()).await {
                Ok(m) => break self.aws_keep(&x, &session, m),
                Err(e) if now() >= until => {
                    break Err(anyhow::anyhow!(
                        "{e}. AWS still refused dine's certificate {limit} seconds after the stack was made"
                    ));
                }
                Err(_) => tokio::time::sleep(std::time::Duration::from_secs(5.min(limit))).await,
            }
        };
        let (state, message, credential) = match outcome {
            Ok(name) => ("connected", None, Some(name)),
            Err(e) => {
                tracing::warn!(id = %x.id, "aws connect failed: {e:#}");
                ("failed", Some(format!("{e:#}")), None)
            }
        };
        let r = self.pending().and_then(|mut list| {
            if let Some(p) = list.iter_mut().find(|p| p.id == x.id) {
                p.state = state.into();
                p.message = message;
                p.credential = credential;
            }
            self.set_pending(&list)
        });
        if let Err(e) = r {
            tracing::error!("recording how Connect AWS went: {e:#}");
        }
    }

    /// Keeps the account AWS just gave a session for; its vault name.
    fn aws_keep(
        &self,
        x: &Pending,
        session: &Session,
        minted: crate::vault::Minted,
    ) -> anyhow::Result<String> {
        let spec = CloudSpec::Aws {
            access_key_id: String::new(),
            role_arn: Some(session.role_arn.clone()),
            external_id: None,
            session_policy: None,
            services: Vec::new(),
            regions: Vec::new(),
            actions: Vec::new(),
            roles_anywhere: Some(RolesAnywhere {
                region: session.region.clone(),
                trust_anchor_arn: session.trust_anchor_arn.clone(),
                profile_arn: session.profile_arn.clone(),
                expires: x.keys.expires(),
            }),
        };
        if let Some(why) = spec.problem() {
            anyhow::bail!(why);
        }
        let name = format!("{}aws-{}", x.prefix, spec.account().unwrap_or_default());
        // The same account connected again through Roles Anywhere takes its
        // place; an account kept with an access key is left alone.
        if let Some(was) = self.vault.list()?.into_iter().find(|c| c.name == name)
            && !matches!(
                &was.cloud,
                Some(CloudSpec::Aws {
                    roles_anywhere: Some(_),
                    ..
                })
            )
        {
            anyhow::bail!(
                "{name} is kept already with an access key; remove it first to connect it without one"
            );
        }
        self.vault.add(Credential {
            name: name.clone(),
            env: crate::vault::cloud_env(&spec).into(),
            value: x.keys.to_value(),
            grant_by_default: Some(false),
            cloud: Some(spec),
            stored: Some(now()),
            cloud_state: Some(CloudState {
                minted: vec![minted],
                ..Default::default()
            }),
            ..Default::default()
        })?;
        tracing::info!(account = %name, "aws connected through roles anywhere");
        Ok(name)
    }

    /// On the relay's host: empties the inbox of the connect callback
    /// (`dine relay callback`, a process of its own on port
    /// `connect_callback::PORT`), handing each stack's report to the
    /// control plane, and keeps the control plane told where the callback
    /// is. dined binds no public port and never touches the relay or the
    /// callback's process. Tests name the port
    /// (`DINE_CONNECT_CALLBACK_PORT`) and the host name
    /// (`DINE_CONNECT_CALLBACK_HOST`).
    pub(super) async fn serve_connect_callback(self: Arc<Self>) -> anyhow::Result<()> {
        let host = match std::env::var("DINE_CONNECT_CALLBACK_HOST") {
            Ok(h) => h,
            Err(_) => crate::relay_host::configured_host(&self.data_dir)
                .ok_or_else(|| anyhow::anyhow!("this machine's relay has no host name"))?,
        };
        let port = match std::env::var("DINE_CONNECT_CALLBACK_PORT") {
            Ok(p) => p.parse()?,
            Err(_) => crate::connect_callback::PORT,
        };
        let url = format!("https://{host}:{port}{}", crate::connect_callback::PATH);
        let dir = self.data_dir.join("connect-callback");
        let d = self.clone();
        let inbox = crate::connect_callback::Inbox::of(&dir);
        tokio::spawn(async move {
            loop {
                inbox
                    .drain(|c| {
                        let d = d.clone();
                        async move { d.callback_forward(c).await }
                    })
                    .await;
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
        });
        tokio::spawn(self.callback_register_loop(url, dir));
        Ok(())
    }

    /// On the machine serving the public callback: where it is, told to
    /// the control plane now and every few minutes, so a link always pins
    /// the certificate it really serves.
    /// Until the callback has made its certificate, it asks again each second.
    pub(super) async fn callback_register_loop(self: Arc<Self>, url: String, dir: PathBuf) {
        loop {
            let Some(pin) = crate::connect_callback::CallbackTls::pin_in(&dir) else {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            };
            let r = match self.is_control_plane() {
                true => self
                    .callback_register(&url, &pin, Some(self.identity.public().to_string()))
                    .map(|_| ()),
                false => self
                    .ask_cp_ok(&dine_proto::Request::CpCallbackRegister {
                        url: url.clone(),
                        pin: pin.clone(),
                    })
                    .await
                    .map(|_| ()),
            };
            if let Err(e) = r {
                tracing::warn!("telling the control plane where the connect callback is: {e:#}");
            }
            tokio::time::sleep(std::time::Duration::from_secs(300)).await;
        }
    }

    /// On the machine serving the public callback: a stack's report, handed
    /// to the control plane.
    pub(super) async fn callback_forward(
        self: &Arc<Self>,
        c: crate::connect_callback::Callback,
    ) -> anyhow::Result<()> {
        if self.is_control_plane() {
            self.aws_callback(&c.code, &c.trust_anchor_arn, &c.profile_arn, &c.role_arn)?;
            return Ok(());
        }
        self.ask_cp_ok(&dine_proto::Request::CpAwsCallback {
            code: c.code,
            trust_anchor_arn: c.trust_anchor_arn,
            profile_arn: c.profile_arn,
            role_arn: c.role_arn,
        })
        .await
        .map(|_| ())
    }
}
