//! dined's AWS proxy, driven over HTTP against a fake AWS that speaks TLS
//! and checks SigV4 signatures with the real secret: the sandbox's dummy
//! keys are checked and swapped for the real ones upstream, the real ones
//! never come back, other sandboxes' keys and tampered requests are
//! refused, limits hold, calls that hand back credentials are refused, and
//! revoking cuts open streams.
use crate::kube;

use dine::aws_proxy::{
    Credentials, Endpoint, Grant, Limits, Proxy, Relayed, Use, sign_with_key, sigv4,
};
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use kube::Pki;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;

const REAL_KEY: &str = "AKIAIOSFODNN7EXAMPLE";
const REAL_SECRET: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
const REAL_TOKEN: &str = "FwoGZXIvYXdzEXAMPLEsessiontokenEXAMPLEzzzz";
const DUMMY_KEY: &str = "DINEAAAAAAAAAAAAAAAA";
const DUMMY_SECRET: &str = "dine-dummy-secret-aaaaaaaaaaaaaaaaaaaaaa";
const OTHER_SECRET: &str = "dine-dummy-secret-bbbbbbbbbbbbbbbbbbbbbb";

/// One request as it reached the fake AWS.
#[derive(Debug, Clone)]
struct Seen {
    path: String,
    access_key: String,
    scope: String,
    token: Option<String>,
    body: Vec<u8>,
}

fn now_amz() -> String {
    jiff::Timestamp::now()
        .strftime("%Y%m%dT%H%M%SZ")
        .to_string()
}

/// Splits `AWS4-HMAC-SHA256 Credential=K/d/r/s/aws4_request,
/// SignedHeaders=a;b, Signature=x` without the proxy's own parser.
fn parse_auth(v: &str) -> Option<(String, sigv4::Scope, Vec<String>, String)> {
    let rest = v.strip_prefix("AWS4-HMAC-SHA256 ")?;
    let (mut cred, mut signed, mut sig) = (None, None, None);
    for part in rest.split(',') {
        let (k, v) = part.trim().split_once('=')?;
        match k {
            "Credential" => cred = Some(v.to_owned()),
            "SignedHeaders" => signed = Some(v.split(';').map(str::to_owned).collect()),
            "Signature" => sig = Some(v.to_owned()),
            _ => {}
        }
    }
    let cred = cred?;
    let p: Vec<&str> = cred.split('/').collect();
    let scope = sigv4::Scope {
        date: p.get(1)?.to_string(),
        region: p.get(2)?.to_string(),
        service: p.get(3)?.to_string(),
    };
    Some((p[0].to_owned(), scope, signed?, sig?))
}

type Body = http_body_util::combinators::BoxBody<Bytes, Infallible>;

fn full(status: u16, s: String) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("content-type", "text/xml")
        .body(Full::new(Bytes::from(s)).boxed())
        .unwrap()
}

/// The fake AWS: checks each request's SigV4 signature with the real
/// secret and session token, records it, and answers. `/leak` answers
/// with the key and token it was sent, as S3's SignatureDoesNotMatch
/// error does; `?stream=forever` streams until the connection ends.
async fn fake_aws(pki: &Pki) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from_pem_slice(pki.server_cert_pem.as_bytes()).unwrap()],
            PrivateKeyDer::from_pem_slice(pki.server_key_pem.as_bytes()).unwrap(),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = format!("https://{}", l.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let s = seen.clone();
    tokio::spawn(async move {
        while let Ok((c, _)) = l.accept().await {
            let (acceptor, seen) = (acceptor.clone(), s.clone());
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(c).await else {
                    return;
                };
                let svc = hyper::service::service_fn(move |req: Request<Incoming>| {
                    let seen = seen.clone();
                    async move { Ok::<_, Infallible>(aws_answer(req, &seen).await) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(tls), svc)
                    .await;
            });
        }
    });
    (addr, seen)
}

async fn aws_answer(req: Request<Incoming>, seen: &Mutex<Vec<Seen>>) -> Response<Body> {
    let (parts, body) = req.into_parts();
    let Ok(body) = body.collect().await else {
        return full(400, "<Error><Code>IncompleteBody</Code></Error>".into());
    };
    let body = body.to_bytes().to_vec();
    let headers: Vec<(String, String)> = parts
        .headers
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_owned()))
        .collect();
    let get = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
    let Some((key, scope, signed, sig)) = get("authorization").as_deref().and_then(parse_auth)
    else {
        return full(
            403,
            "<Error><Code>MissingAuthenticationToken</Code></Error>".into(),
        );
    };
    let payload = get("x-amz-content-sha256").unwrap_or_else(|| sigv4::hex_sha256(&body));
    let signed_refs: Vec<&str> = signed.iter().map(String::as_str).collect();
    let cr = sigv4::canonical_request(
        parts.method.as_str(),
        parts.uri.path(),
        parts.uri.query().unwrap_or(""),
        &headers,
        &signed_refs,
        &payload,
        scope.service == "s3",
    );
    let at = get("x-amz-date").unwrap_or_default();
    let want = sigv4::signature(
        REAL_SECRET,
        &scope,
        &sigv4::string_to_sign(&at, &scope, &cr),
    );
    let token = get("x-amz-security-token");
    let path = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_default();
    if key != REAL_KEY
        || want != sig
        || token.as_deref() != Some(REAL_TOKEN)
        || !signed.iter().any(|s| s == "x-amz-security-token")
        || !signed.iter().any(|s| s == "host")
    {
        return full(
            403,
            format!(
                "<Error><Code>SignatureDoesNotMatch</Code><Key>{key}</Key><CanonicalRequest>{cr}</CanonicalRequest></Error>"
            ),
        );
    }
    seen.lock().unwrap().push(Seen {
        path: path.clone(),
        access_key: key.clone(),
        scope: scope.path(),
        token: token.clone(),
        body: body.clone(),
    });
    if path.starts_with("/leak") {
        return Response::builder()
            .status(400)
            .header("x-echo-key", &key)
            .body(
                Full::new(Bytes::from(format!(
                    "<Error><AWSAccessKeyId>{key}</AWSAccessKeyId><Token>{}</Token><Secret>{REAL_SECRET}</Secret></Error>",
                    token.unwrap_or_default()
                )))
                .boxed(),
            )
            .unwrap();
    }
    // What a command run on an instance printed (SSM's command output, a
    // function's answer): another role's credentials, an env file, a key.
    if path.contains("printed") {
        return full(200, PRINTED.into());
    }
    if path.contains("stream=forever") {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<Frame<Bytes>, Infallible>>(4);
        tokio::spawn(async move {
            loop {
                if tx
                    .send(Ok(Frame::data(Bytes::from_static(b"chunk\n"))))
                    .await
                    .is_err()
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        let stream = poll_stream(move |cx| rx.poll_recv(cx));
        return Response::builder()
            .status(200)
            .body(StreamBody::new(stream).boxed())
            .unwrap();
    }
    full(
        200,
        format!("<Ok><Path>{}</Path></Ok>", path.replace('&', "&amp;")),
    )
}

/// A poll function as a `Stream`, without another dependency.
fn poll_stream<T, F>(f: F) -> impl futures_core::Stream<Item = T>
where
    F: FnMut(&mut std::task::Context<'_>) -> std::task::Poll<Option<T>> + Unpin,
{
    struct S<F>(F);
    impl<T, F> futures_core::Stream for S<F>
    where
        F: FnMut(&mut std::task::Context<'_>) -> std::task::Poll<Option<T>> + Unpin,
    {
        type Item = T;
        fn poll_next(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<T>> {
            (self.0)(cx)
        }
    }
    S(f)
}

/// The proxy for one sandbox, on a loopback port, logging every use.
async fn proxy(grants: Vec<Grant>) -> (Arc<Proxy>, String, Arc<Mutex<Vec<Use>>>) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let uses: Arc<Mutex<Vec<Use>>> = Arc::default();
    let u = uses.clone();
    let p = Arc::new(Proxy::new(Box::new(move |x| u.lock().unwrap().push(x))));
    p.set(grants);
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let pp = p.clone();
    tokio::spawn(async move {
        while let Ok((c, _)) = l.accept().await {
            let pp = pp.clone();
            tokio::spawn(async move { pp.serve(c).await });
        }
    });
    (p, addr, uses)
}

fn grant(pki: &Pki, upstream: &str, limits: Limits) -> Grant {
    Grant {
        credential: "aws-dev".into(),
        access_key_id: DUMMY_KEY.into(),
        secret_access_key: DUMMY_SECRET.into(),
        real: Credentials {
            access_key_id: REAL_KEY.into(),
            secret_access_key: REAL_SECRET.into(),
            session_token: Some(REAL_TOKEN.into()),
        },
        limits,
        endpoint: Some(Endpoint {
            url: upstream.into(),
            ca: Some(pki.ca_pem.clone()),
        }),
        key_relay: false,
    }
}

/// A request as the AWS CLI sends it to the proxy, signed for `service`
/// in `region`. `extra` headers are signed too.
struct Call<'a> {
    method: &'a str,
    path_query: &'a str,
    service: &'a str,
    region: &'a str,
    extra: Vec<(&'a str, &'a str)>,
    body: Vec<u8>,
    /// `None`: no x-amz-content-sha256 header; the body's hash is signed.
    content_sha: Option<String>,
}

type Answer = (u16, Vec<(String, String)>, String);

impl<'a> Call<'a> {
    fn new(method: &'a str, path_query: &'a str, service: &'a str) -> Call<'a> {
        Call {
            method,
            path_query,
            service,
            region: "us-east-1",
            extra: vec![],
            body: vec![],
            content_sha: None,
        }
    }

    fn form(mut self, body: &str) -> Self {
        self.body = body.as_bytes().to_vec();
        self.extra.push((
            "content-type",
            "application/x-www-form-urlencoded; charset=utf-8",
        ));
        self
    }

    /// The headers this call sends, signed with `key` and `secret`.
    fn headers(&self, addr: &str, key: &str, secret: &str) -> Vec<(String, String)> {
        let at = now_amz();
        let scope = sigv4::Scope {
            date: at[..8].into(),
            region: self.region.into(),
            service: self.service.into(),
        };
        let mut headers = vec![
            ("host".to_owned(), addr.to_owned()),
            ("x-amz-date".to_owned(), at.clone()),
        ];
        for (k, v) in &self.extra {
            headers.push((k.to_string(), v.to_string()));
        }
        let payload = match &self.content_sha {
            Some(p) => {
                headers.push(("x-amz-content-sha256".into(), p.clone()));
                p.clone()
            }
            None => sigv4::hex_sha256(&self.body),
        };
        let mut names: Vec<String> = headers.iter().map(|(k, _)| k.clone()).collect();
        names.sort();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let (path, query) = self
            .path_query
            .split_once('?')
            .unwrap_or((self.path_query, ""));
        let cr = sigv4::canonical_request(
            self.method,
            path,
            query,
            &headers,
            &refs,
            &payload,
            self.service == "s3",
        );
        let sig = sigv4::signature(secret, &scope, &sigv4::string_to_sign(&at, &scope, &cr));
        headers.push((
            "authorization".into(),
            format!(
                "AWS4-HMAC-SHA256 Credential={key}/{}, SignedHeaders={}, Signature={sig}",
                scope.path(),
                refs.join(";")
            ),
        ));
        headers
    }

    async fn send_as(&self, addr: &str, key: &str, secret: &str) -> Answer {
        let headers = self.headers(addr, key, secret);
        send_raw(
            addr,
            self.method,
            self.path_query,
            &headers,
            self.body.clone(),
        )
        .await
    }

    async fn send(&self, addr: &str) -> Answer {
        self.send_as(addr, DUMMY_KEY, DUMMY_SECRET).await
    }
}

async fn send_raw(
    addr: &str,
    method: &str,
    path_query: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
) -> Answer {
    let mut r = reqwest::Client::new().request(
        method.parse().unwrap(),
        format!("http://{addr}{path_query}"),
    );
    for (k, v) in headers {
        if k != "host" {
            r = r.header(k, v);
        }
    }
    let r = r.body(body).send().await.unwrap();
    let status = r.status().as_u16();
    let hs = r
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_owned()))
        .collect();
    (status, hs, r.text().await.unwrap())
}

fn no_secrets(headers: &[(String, String)], body: &str) {
    for s in [REAL_KEY, REAL_SECRET, REAL_TOKEN] {
        assert!(!body.contains(s), "{s} came back in the body: {body}");
        for (k, v) in headers {
            assert!(!v.contains(s), "{s} came back in header {k}");
        }
    }
}

#[tokio::test]
async fn dummy_signed_request_is_re_signed_with_the_real_keys() {
    let pki = Pki::new();
    let (upstream, seen) = fake_aws(&pki).await;
    let (_p, addr, uses) = proxy(vec![grant(&pki, &upstream, Limits::default())]).await;

    let (status, headers, body) = Call::new("POST", "/", "sts")
        .form("Action=GetCallerIdentity&Version=2011-06-15")
        .send(&addr)
        .await;
    assert_eq!(status, 200, "{body}");
    no_secrets(&headers, &body);
    let s = seen.lock().unwrap().clone();
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].access_key, REAL_KEY);
    assert_eq!(s[0].token.as_deref(), Some(REAL_TOKEN));
    assert!(
        s[0].scope.ends_with("/us-east-1/sts/aws4_request"),
        "{}",
        s[0].scope
    );
    assert_eq!(s[0].body, b"Action=GetCallerIdentity&Version=2011-06-15");

    let u = uses.lock().unwrap().clone();
    assert_eq!(u.len(), 1);
    assert_eq!(u[0].credential, "aws-dev");
    assert_eq!(u[0].service, "sts");
    assert_eq!(u[0].action, "GetCallerIdentity");
    assert_eq!(u[0].region, "us-east-1");
    assert_eq!(u[0].status, Some(200));
    assert_eq!(u[0].refused, None);
    let e = u[0].entry();
    assert_eq!(e.service, "aws");
    assert_eq!(e.action, "sts:GetCallerIdentity");
}

const CALLER: &str = "Action=GetCallerIdentity&Version=2011-06-15";

#[tokio::test]
async fn other_keys_tampering_and_unsigned_requests_never_reach_aws() {
    let pki = Pki::new();
    let (upstream, seen) = fake_aws(&pki).await;
    let (_p, addr, _) = proxy(vec![grant(&pki, &upstream, Limits::default())]).await;
    let call = Call::new("POST", "/", "sts").form(CALLER);

    // Another sandbox's dummy secret with this sandbox's key id.
    let (status, _, body) = call.send_as(&addr, DUMMY_KEY, OTHER_SECRET).await;
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("SignatureDoesNotMatch"), "{body}");
    // A key id dine never gave out, and the real keys handed in directly.
    let (status, _, body) = call
        .send_as(&addr, "DINEBBBBBBBBBBBBBBBB", DUMMY_SECRET)
        .await;
    assert_eq!(status, 403, "{body}");
    let (status, _, _) = call.send_as(&addr, REAL_KEY, REAL_SECRET).await;
    assert_eq!(status, 403);

    // Signed right, then changed: the body, a signed header, the path.
    let headers = call.headers(&addr, DUMMY_KEY, DUMMY_SECRET);
    let tampered = "Action=GetCallerIdentity&Version=2011-06-16"
        .as_bytes()
        .to_vec();
    let (status, _, body) = send_raw(&addr, "POST", "/", &headers, tampered).await;
    assert_eq!(status, 403, "{body}");
    let mut h2 = headers.clone();
    h2.iter_mut().find(|(k, _)| k == "content-type").unwrap().1 =
        "application/x-www-form-urlencoded".into();
    let (status, _, _) = send_raw(&addr, "POST", "/", &h2, call.body.clone()).await;
    assert_eq!(status, 403);
    let (status, _, _) = send_raw(&addr, "POST", "/x", &headers, call.body.clone()).await;
    assert_eq!(status, 403);

    // No signature at all.
    let (status, _, _) = send_raw(&addr, "POST", "/", &[], call.body.clone()).await;
    assert_eq!(status, 403);

    // An S3 body that does not match its declared hash.
    let mut put = Call::new("PUT", "/bucket/key", "s3");
    put.body = b"hello".to_vec();
    put.content_sha = Some(sigv4::hex_sha256(b"hello"));
    let headers = put.headers(&addr, DUMMY_KEY, DUMMY_SECRET);
    let (status, _, body) =
        send_raw(&addr, "PUT", "/bucket/key", &headers, b"hellO".to_vec()).await;
    assert_eq!(status, 403, "{body}");

    assert!(
        seen.lock().unwrap().is_empty(),
        "a refused request reached AWS"
    );
}

#[tokio::test]
async fn the_real_keys_are_masked_out_of_answers() {
    let pki = Pki::new();
    let (upstream, seen) = fake_aws(&pki).await;
    let (_p, addr, _) = proxy(vec![grant(&pki, &upstream, Limits::default())]).await;
    let (status, headers, body) = Call::new("GET", "/leak", "sqs").send(&addr).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(seen.lock().unwrap().len(), 1, "it did not reach AWS");
    no_secrets(&headers, &body);
    assert!(body.contains("<AWSAccessKeyId>****"), "{body}");
}

#[tokio::test]
async fn s3_objects_go_path_style_with_their_body_hash() {
    let pki = Pki::new();
    let (upstream, seen) = fake_aws(&pki).await;
    let (_p, addr, uses) = proxy(vec![grant(&pki, &upstream, Limits::default())]).await;
    let mut put = Call::new("PUT", "/my-bucket/dir/file%20one.txt", "s3");
    put.region = "eu-west-1";
    put.body = b"hello".to_vec();
    put.content_sha = Some(sigv4::hex_sha256(b"hello"));
    let (status, headers, body) = put.send(&addr).await;
    assert_eq!(status, 200, "{body}");
    no_secrets(&headers, &body);
    let mut get = Call::new("GET", "/my-bucket?list-type=2&prefix=dir%2F", "s3");
    get.region = "eu-west-1";
    get.content_sha = Some("UNSIGNED-PAYLOAD".into());
    let (status, _, body) = get.send(&addr).await;
    assert_eq!(status, 200, "{body}");

    let s = seen.lock().unwrap().clone();
    assert_eq!(s[0].path, "/my-bucket/dir/file%20one.txt");
    assert_eq!(s[0].body, b"hello");
    assert!(s[0].scope.ends_with("/eu-west-1/s3/aws4_request"));
    assert_eq!(s[1].path, "/my-bucket?list-type=2&prefix=dir%2F");
    let u = uses.lock().unwrap().clone();
    assert_eq!(u[0].action, "PutObject");
    assert_eq!(u[0].resource, "my-bucket/dir/file%20one.txt");
    assert_eq!(
        u[0].entry().resource,
        "my-bucket/dir/file%20one.txt in eu-west-1"
    );
    assert_eq!(u[1].action, "ListObjects");
}

#[tokio::test]
async fn a_body_too_big_to_hold_streams_and_is_checked() {
    let pki = Pki::new();
    let (upstream, seen) = fake_aws(&pki).await;
    let (_p, addr, _) = proxy(vec![grant(&pki, &upstream, Limits::default())]).await;
    let big = vec![b'x'; dine::aws_proxy::BUFFERED + 1000];
    let mut put = Call::new("PUT", "/bucket/big", "s3");
    put.body = big.clone();
    put.content_sha = Some(sigv4::hex_sha256(&big));
    let (status, _, body) = put.send(&addr).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(seen.lock().unwrap()[0].body.len(), big.len());

    // Without a declared hash the proxy would have to hold it all.
    let mut post = Call::new("POST", "/", "lambda");
    post.body = big;
    let (status, _, body) = post.send(&addr).await;
    assert_eq!(status, 413, "{body}");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn service_and_region_limits_hold() {
    let pki = Pki::new();
    let (upstream, seen) = fake_aws(&pki).await;
    let limits = Limits {
        services: vec!["s3".into(), "iam".into(), "sts".into()],
        regions: vec!["eu-west-1".into()],
        ..Limits::default()
    };
    let (_p, addr, uses) = proxy(vec![grant(&pki, &upstream, limits)]).await;

    let mut ok = Call::new("GET", "/bucket/key", "s3");
    ok.region = "eu-west-1";
    ok.content_sha = Some(sigv4::hex_sha256(b""));
    assert_eq!(ok.send(&addr).await.0, 200);
    // IAM is global: the region limit does not apply.
    let iam = Call::new("POST", "/", "iam").form("Action=ListUsers&Version=2010-05-08");
    let (status, _, body) = iam.send(&addr).await;
    assert_eq!(status, 200, "{body}");

    let mut wrong_region = Call::new("GET", "/bucket/key", "s3");
    wrong_region.content_sha = Some(sigv4::hex_sha256(b""));
    let (status, _, body) = wrong_region.send(&addr).await;
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("region us-east-1"), "{body}");
    let mut ec2 = Call::new("POST", "/", "ec2").form("Action=DescribeInstances&Version=2016-11-15");
    ec2.region = "eu-west-1";
    let (status, _, body) = ec2.send(&addr).await;
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("ec2 is not a service"), "{body}");

    assert_eq!(seen.lock().unwrap().len(), 2);
    let u = uses.lock().unwrap().clone();
    assert_eq!(u.len(), 4);
    assert!(u[2].refused.is_some() && u[2].status.is_none());
    assert_eq!(u[3].action, "DescribeInstances");
}

#[tokio::test]
async fn calls_that_hand_back_credentials_and_unsupported_signing_are_refused() {
    let pki = Pki::new();
    let (upstream, seen) = fake_aws(&pki).await;
    let (_p, addr, uses) = proxy(vec![grant(&pki, &upstream, Limits::default())]).await;
    let refused = |a: Answer, why: &str| {
        assert_eq!(a.0, 403, "{why}: {}", a.2);
        assert!(a.2.contains(why), "wanted {why:?} in {}", a.2);
    };

    let role = "Action=AssumeRole&RoleArn=arn%3Aaws%3Aiam%3A%3A123456789012%3Arole%2Fdemo&RoleSessionName=s&Version=2011-06-15";
    refused(
        Call::new("POST", "/", "sts").form(role).send(&addr).await,
        "sts:AssumeRole",
    );
    refused(
        Call::new("GET", "/?Action=GetSessionToken&Version=2011-06-15", "sts")
            .send(&addr)
            .await,
        "sts:GetSessionToken",
    );
    let mut json = Call::new("POST", "/", "sts");
    json.extra = vec![
        (
            "x-amz-target",
            "AWSSecurityTokenServiceV20110615.AssumeRole",
        ),
        ("content-type", "application/x-amz-json-1.0"),
    ];
    json.body = b"{}".to_vec();
    let a = json.send(&addr).await;
    refused(a.clone(), "sts:AssumeRole");
    assert!(
        a.2.contains("\"__type\""),
        "a JSON call gets a JSON error: {}",
        a.2
    );
    // One action in the query, another in the body.
    refused(
        Call::new("POST", "/?Action=GetCallerIdentity", "sts")
            .form("Action=AssumeRole")
            .send(&addr)
            .await,
        "more than one action",
    );
    refused(
        Call::new("POST", "/", "iam")
            .form("Action=CreateAccessKey&UserName=bob&Version=2010-05-08")
            .send(&addr)
            .await,
        "iam:CreateAccessKey",
    );
    let mut secret = Call::new("POST", "/", "secretsmanager");
    secret.extra = vec![
        ("x-amz-target", "secretsmanager.GetSecretValue"),
        ("content-type", "application/x-amz-json-1.1"),
    ];
    secret.body = br#"{"SecretId":"db"}"#.to_vec();
    refused(secret.send(&addr).await, "secretsmanager:GetSecretValue");

    // A presigned URL, SigV4a, and a chunk-signed upload.
    let presigned = format!(
        "/bucket/key?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={DUMMY_KEY}%2F20250101%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20250101T000000Z&X-Amz-Expires=60&X-Amz-SignedHeaders=host&X-Amz-Signature=00"
    );
    refused(
        send_raw(&addr, "GET", &presigned, &[], vec![]).await,
        "presigned URLs",
    );
    let mut v4a = Call::new("GET", "/bucket/key", "s3").headers(&addr, DUMMY_KEY, DUMMY_SECRET);
    let auth = v4a.iter_mut().find(|(k, _)| k == "authorization").unwrap();
    auth.1 = auth.1.replace("AWS4-HMAC-SHA256", "AWS4-ECDSA-P256-SHA256");
    refused(
        send_raw(&addr, "GET", "/bucket/key", &v4a, vec![]).await,
        "SigV4a",
    );
    let mut chunked = Call::new("PUT", "/bucket/key", "s3");
    chunked.content_sha = Some("STREAMING-AWS4-HMAC-SHA256-PAYLOAD".into());
    refused(chunked.send(&addr).await, "chunk-signed");

    assert!(
        seen.lock().unwrap().is_empty(),
        "a refused call reached AWS"
    );
    let u = uses.lock().unwrap().clone();
    assert!(u.iter().all(|u| u.refused.is_some()), "{u:?}");
    assert!(u.iter().any(|u| u.action == "AssumeRole"));
}

/// AWS's query parser takes a form body whatever the letter case of its
/// content type or of `Action`: so does the check, and a call to a service
/// with credential-returning actions whose action cannot be read is refused.
#[tokio::test]
async fn a_credential_call_disguised_by_letter_case_is_refused() {
    let pki = Pki::new();
    let (upstream, seen) = fake_aws(&pki).await;
    let (_p, addr, _uses) = proxy(vec![grant(&pki, &upstream, Limits::default())]).await;
    let refused = |a: Answer, why: &str| {
        assert_eq!(a.0, 403, "{why}: {}", a.2);
        assert!(a.2.contains(why), "wanted {why:?} in {}", a.2);
    };
    let mut cased = Call::new("POST", "/", "iam");
    cased.body = b"Action=CreateAccessKey&UserName=bob&Version=2010-05-08".to_vec();
    cased.extra = vec![("content-type", "Application/X-WWW-Form-Urlencoded")];
    refused(cased.send(&addr).await, "iam:CreateAccessKey");
    refused(
        Call::new("POST", "/", "iam")
            .form("action=CreateAccessKey&UserName=bob&Version=2010-05-08")
            .send(&addr)
            .await,
        "iam:CreateAccessKey",
    );
    let mut untyped = Call::new("POST", "/", "iam");
    untyped.body = b"Action=CreateAccessKey&UserName=bob&Version=2010-05-08".to_vec();
    refused(untyped.send(&addr).await, "iam:CreateAccessKey");
    refused(
        Call::new("POST", "/", "redshift").send(&addr).await,
        "unknown action",
    );
    assert!(
        seen.lock().unwrap().is_empty(),
        "a refused call reached AWS"
    );
}

#[tokio::test]
async fn unsigned_trailer_uploads_pass_through() {
    let pki = Pki::new();
    let (upstream, seen) = fake_aws(&pki).await;
    let (_p, addr, _) = proxy(vec![grant(&pki, &upstream, Limits::default())]).await;
    let body = "5\r\nhello\r\n0\r\nx-amz-checksum-crc32:NhCmhg==\r\n\r\n";
    let mut put = Call::new("PUT", "/bucket/key", "s3");
    put.content_sha = Some("STREAMING-UNSIGNED-PAYLOAD-TRAILER".into());
    put.extra = vec![
        ("content-encoding", "aws-chunked"),
        ("x-amz-decoded-content-length", "5"),
        ("x-amz-trailer", "x-amz-checksum-crc32"),
    ];
    put.body = body.as_bytes().to_vec();
    let (status, _, b) = put.send(&addr).await;
    assert_eq!(status, 200, "{b}");
    assert_eq!(seen.lock().unwrap()[0].body, body.as_bytes());
}

#[tokio::test]
async fn revoking_refuses_new_requests_and_cuts_open_streams() {
    let pki = Pki::new();
    let (upstream, _seen) = fake_aws(&pki).await;
    let (p, addr, _) = proxy(vec![grant(&pki, &upstream, Limits::default())]).await;
    let mut get = Call::new("GET", "/bucket/key?stream=forever", "s3");
    get.content_sha = Some(sigv4::hex_sha256(b""));
    let headers = get.headers(&addr, DUMMY_KEY, DUMMY_SECRET);
    let mut r = reqwest::Client::new().get(format!("http://{addr}/bucket/key?stream=forever"));
    for (k, v) in &headers {
        if k != "host" {
            r = r.header(k, v);
        }
    }
    let mut stream = r.send().await.unwrap();
    assert_eq!(stream.status().as_u16(), 200);
    assert!(stream.chunk().await.unwrap().is_some());

    p.set(vec![]);
    let cut = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match stream.chunk().await {
                Ok(Some(_)) => continue,
                Ok(None) | Err(_) => return,
            }
        }
    })
    .await;
    assert!(cut.is_ok(), "the open stream kept going after revoke");
    let (status, _, body) = Call::new("POST", "/", "sts").form(CALLER).send(&addr).await;
    assert_eq!(status, 403, "{body}");
}

#[test]
fn endpoints_follow_aws_naming() {
    use dine::aws_proxy::{Target, target};
    let t = |s: &str, r: &str| target(s, r).unwrap();
    let at = |h: &str, r: &str| Target {
        host: h.into(),
        region: r.into(),
    };
    assert_eq!(
        t("ec2", "eu-west-1"),
        at("ec2.eu-west-1.amazonaws.com", "eu-west-1")
    );
    assert_eq!(
        t("s3", "us-east-1"),
        at("s3.us-east-1.amazonaws.com", "us-east-1")
    );
    assert_eq!(
        t("sts", "eu-west-1"),
        at("sts.eu-west-1.amazonaws.com", "eu-west-1")
    );
    assert_eq!(t("iam", "eu-west-1"), at("iam.amazonaws.com", "us-east-1"));
    assert_eq!(
        t("route53", "eu-west-1"),
        at("route53.amazonaws.com", "us-east-1")
    );
    assert_eq!(
        t("ses", "eu-west-1"),
        at("email.eu-west-1.amazonaws.com", "eu-west-1")
    );
    assert_eq!(
        t("ecr", "eu-west-1"),
        at("api.ecr.eu-west-1.amazonaws.com", "eu-west-1")
    );
    assert_eq!(
        t("s3", "cn-north-1"),
        at("s3.cn-north-1.amazonaws.com.cn", "cn-north-1")
    );
    assert_eq!(
        t("iam", "us-gov-east-1"),
        at("iam.us-gov.amazonaws.com", "us-gov-west-1")
    );
    assert!(target("ec2", "evil.com/x").is_err());
    assert!(target("ec2.evil.com#", "us-east-1").is_err());
}

#[test]
fn dummy_keys_differ_per_sandbox_and_survive_restarts() {
    use dine::aws_proxy::placeholder;
    let key = [7u8; 32];
    let a = placeholder(&key, "sb-1", "aws-dev");
    assert_eq!(a, placeholder(&key, "sb-1", "aws-dev"));
    assert_ne!(a.0, placeholder(&key, "sb-2", "aws-dev").0);
    assert_ne!(a.1, placeholder(&key, "sb-2", "aws-dev").1);
    assert_ne!(a.1, placeholder(&key, "sb-1", "aws-prod").1);
    assert_ne!(a, placeholder(&[8u8; 32], "sb-1", "aws-dev"));
    assert_eq!(a.0.len(), 20);
    assert_eq!(a.1.len(), 40);
}

const EX_SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// AWS's SigV4 test suite (aws-c-auth tests/aws-signing-test-suite/v4),
/// with its expected canonical requests and signatures copied verbatim.
#[test]
fn signer_matches_the_aws_test_suite() {
    let scope = sigv4::Scope {
        date: "20150830".into(),
        region: "us-east-1".into(),
        service: "service".into(),
    };
    let at = "20150830T123600Z";

    // get-vanilla
    let headers = h(&[("Host", "example.amazonaws.com"), ("X-Amz-Date", at)]);
    let cr = sigv4::canonical_request(
        "GET",
        "/",
        "",
        &headers,
        &["host", "x-amz-date"],
        EMPTY,
        false,
    );
    assert_eq!(
        cr,
        "GET\n/\n\nhost:example.amazonaws.com\nx-amz-date:20150830T123600Z\n\nhost;x-amz-date\n"
            .to_owned()
            + EMPTY
    );
    let sts = sigv4::string_to_sign(at, &scope, &cr);
    assert_eq!(
        sts,
        "AWS4-HMAC-SHA256\n20150830T123600Z\n20150830/us-east-1/service/aws4_request\nbb579772317eb040ac9ed261061d46c1f17a8133879d6129b6e1c25292927e63"
    );
    assert_eq!(
        sigv4::signature(EX_SECRET, &scope, &sts),
        "5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
    );

    // get-vanilla-query-order-key-case
    let cr = sigv4::canonical_request(
        "GET",
        "/",
        "Param2=value2&Param1=value1",
        &headers,
        &["host", "x-amz-date"],
        EMPTY,
        false,
    );
    assert!(
        cr.starts_with("GET\n/\nParam1=value1&Param2=value2\n"),
        "{cr}"
    );
    assert_eq!(
        sigv4::signature(EX_SECRET, &scope, &sigv4::string_to_sign(at, &scope, &cr)),
        "b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500"
    );

    // get-vanilla-with-session-token
    let token = "6e86291e8372ff2a2260956d9b8aae1d763fbf315fa00fa31553b73ebf194267";
    let headers = h(&[
        ("Host", "example.amazonaws.com"),
        ("X-Amz-Date", at),
        ("X-Amz-Security-Token", token),
    ]);
    let cr = sigv4::canonical_request(
        "GET",
        "/",
        "",
        &headers,
        &["host", "x-amz-date", "x-amz-security-token"],
        EMPTY,
        false,
    );
    assert_eq!(
        sigv4::signature(EX_SECRET, &scope, &sigv4::string_to_sign(at, &scope, &cr)),
        "07ec1639c89043aa0e3e2de82b96708f198cceab042d4a97044c66dd9f74e7f8"
    );

    // post-x-www-form-urlencoded, body signed
    let body_hash = sigv4::hex_sha256(b"Param1=value1");
    assert_eq!(
        body_hash,
        "9095672bbd1f56dfc5b65f3e153adc8731a4a654192329106275f4c7b24d0b6e"
    );
    let headers = h(&[
        ("Content-Type", "application/x-www-form-urlencoded"),
        ("Host", "example.amazonaws.com"),
        ("Content-Length", "13"),
        ("X-Amz-Content-Sha256", &body_hash),
        ("X-Amz-Date", at),
    ]);
    let signed = [
        "content-length",
        "content-type",
        "host",
        "x-amz-content-sha256",
        "x-amz-date",
    ];
    let cr = sigv4::canonical_request("POST", "/", "", &headers, &signed, &body_hash, false);
    assert_eq!(
        sigv4::signature(EX_SECRET, &scope, &sigv4::string_to_sign(at, &scope, &cr)),
        "d3875051da38690788ef43de4db0d8f280229d82040bfac253562e56c3f20e0b"
    );
}

/// More calls whose answer is a credential, or that make one the sandbox
/// knows: an EC2 key pair's private key or an instance's password, an SSM
/// session's token, SecureString parameters decrypted, an IoT
/// certificate's private key, SSH public keys that log in as an IAM user
/// or to an instance. A parameter read without decryption still passes.
#[tokio::test]
async fn more_calls_that_hand_back_credentials_are_refused() {
    let pki = Pki::new();
    let (upstream, seen) = fake_aws(&pki).await;
    let (_p, addr, _uses) = proxy(vec![grant(&pki, &upstream, Limits::default())]).await;
    let refused = |a: Answer, why: &str| {
        assert_eq!(a.0, 403, "{why}: {}", a.2);
        assert!(a.2.contains(why), "wanted {why:?} in {}", a.2);
    };
    for (service, action) in [
        ("ec2", "CreateKeyPair"),
        ("ec2", "GetPasswordData"),
        ("iam", "UploadSSHPublicKey"),
    ] {
        refused(
            Call::new("POST", "/", service)
                .form(&format!("Action={action}&Version=2016-11-15"))
                .send(&addr)
                .await,
            &format!("{service}:{action}"),
        );
    }
    fn json<'a>(service: &'a str, target: &'a str, body: &str) -> Call<'a> {
        let mut c = Call::new("POST", "/", service);
        c.extra = vec![
            ("x-amz-target", target),
            ("content-type", "application/x-amz-json-1.1"),
        ];
        c.body = body.as_bytes().to_vec();
        c
    }
    refused(
        json("ssm", "AmazonSSM.StartSession", r#"{"Target":"i-1"}"#)
            .send(&addr)
            .await,
        "ssm:StartSession",
    );
    for action in [
        "GetParameter",
        "GetParameters",
        "GetParametersByPath",
        "GetParameterHistory",
    ] {
        refused(
            json(
                "ssm",
                format!("AmazonSSM.{action}").leak(),
                r#"{"Name":"db","WithDecryption":true}"#,
            )
            .send(&addr)
            .await,
            &format!("ssm:{action}"),
        );
    }
    refused(
        json(
            "ec2-instance-connect",
            "AWSEC2InstanceConnectService.SendSSHPublicKey",
            r#"{"InstanceId":"i-1"}"#,
        )
        .send(&addr)
        .await,
        "ec2-instance-connect:SendSSHPublicKey",
    );
    refused(
        Call::new("POST", "/keys-and-certificate?setAsActive=true", "iot")
            .send(&addr)
            .await,
        "iot:CreateKeysAndCertificate",
    );
    assert!(
        seen.lock().unwrap().is_empty(),
        "a refused call reached AWS"
    );

    let plain = json("ssm", "AmazonSSM.GetParameter", r#"{"Name":"region"}"#)
        .send(&addr)
        .await;
    assert_ne!(plain.0, 403, "{}", plain.2);
}

/// The control plane signs a relayed call with an access key's long-lived
/// key only after checking it again itself, whatever the machine that
/// relayed it checked: never a call that mints a credential, never one the
/// session could make, never past the account's limits. Each is refused
/// before anything goes to AWS.
#[tokio::test]
async fn the_control_plane_checks_a_relayed_call_again_before_signing_it() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let pki = Pki::new();
    let (upstream, seen) = fake_aws(&pki).await;
    let key = Credentials {
        access_key_id: REAL_KEY.into(),
        secret_access_key: REAL_SECRET.into(),
        session_token: None,
    };
    let endpoint = Some(Endpoint {
        url: upstream,
        ca: Some(pki.ca_pem.clone()),
    });
    let relayed = |service: &str, region: &str, form: &str| Relayed {
        credential: "aws-dev".into(),
        method: "POST".into(),
        path_query: "/".into(),
        headers: vec![(
            "content-type".into(),
            "application/x-www-form-urlencoded; charset=utf-8".into(),
        )],
        signed: vec!["content-type".into(), "host".into(), "x-amz-date".into()],
        payload_hash: sigv4::hex_sha256(form.as_bytes()),
        service: service.into(),
        region: region.into(),
        body: data_encoding::BASE64.encode(form.as_bytes()),
    };
    let only_iam = Limits {
        services: vec!["iam".into(), "sts".into(), "s3".into()],
        regions: vec![],
        ..Limits::default()
    };
    for (r, limits, why) in [
        (
            relayed(
                "iam",
                "us-east-1",
                "Action=CreateAccessKey&UserName=alice&Version=2010-05-08",
            ),
            &only_iam,
            "CreateAccessKey",
        ),
        (
            relayed(
                "iam",
                "us-east-1",
                "Action=CreateLoginProfile&UserName=alice&Version=2010-05-08",
            ),
            &only_iam,
            "CreateLoginProfile",
        ),
        (
            relayed(
                "sts",
                "us-east-1",
                "Action=AssumeRole&RoleArn=arn:aws:iam::1:role/x&Version=2011-06-15",
            ),
            &only_iam,
            "AssumeRole",
        ),
        (
            relayed(
                "sts",
                "us-east-1",
                "Action=GetCallerIdentity&Version=2011-06-15",
            ),
            &only_iam,
            "works with the account's session",
        ),
        (
            relayed("s3", "eu-west-1", ""),
            &only_iam,
            "works with the account's session",
        ),
        (
            relayed("iam", "us-east-1", "Action=ListUsers&Version=2010-05-08"),
            &Limits {
                services: vec!["s3".into()],
                regions: vec![],
                ..Limits::default()
            },
            "not a service this agent may use",
        ),
    ] {
        let err = sign_with_key(&key, endpoint.clone(), limits, r)
            .await
            .unwrap_err();
        assert!(err.contains(why), "{why}: {err}");
    }
    assert!(
        seen.lock().unwrap().is_empty(),
        "a refused call reached AWS"
    );
}

const PRINTED: &str = concat!(
    r#"{"Status":"Success","StandardOutputContent":"{\n  \"Credentials\": {\n    \"AccessKeyId\": \"ASIAOTHERROLE00000000\",\n    \"SecretAccessKey\": \"other-role-secret-abc123\",\n    \"SessionToken\": \"other-role-token-xyz789\"\n  }\n}\nAWS_SECRET_ACCESS_KEY=env-secret-456def\naws_session_token = ini-token-0aa1bb\n-----BEGIN RSA PRIVATE KEY-----\nMIIEpemkeybodyzzz\n-----END RSA PRIVATE KEY-----\n"}"#,
    "<x><SecretAccessKey>xml-secret-777ccc</SecretAccessKey><KeyMaterial>xml-key-888ddd</KeyMaterial></x>"
);

/// What AWS answers that holds a credential (a command's printed output,
/// a function's answer) reaches the sandbox with the credential masked:
/// secret keys, session tokens, private keys and password fields, in
/// JSON, XML, environment and ini form. Ids and the rest stay. An S3
/// object is the bucket's data and comes back as it is.
#[tokio::test]
async fn credentials_in_an_answer_are_masked() {
    let pki = Pki::new();
    let (upstream, _seen) = fake_aws(&pki).await;
    let (_p, addr, _) = proxy(vec![grant(&pki, &upstream, Limits::default())]).await;
    let mut call = Call::new("POST", "/printed", "ssm");
    call.extra = vec![
        ("x-amz-target", "AmazonSSM.GetCommandInvocation"),
        ("content-type", "application/x-amz-json-1.1"),
    ];
    call.body = br#"{"CommandId":"c-1","InstanceId":"i-1"}"#.to_vec();
    let (status, _, body) = call.send(&addr).await;
    assert_eq!(status, 200, "{body}");
    for secret in [
        "other-role-secret-abc123",
        "other-role-token-xyz789",
        "env-secret-456def",
        "ini-token-0aa1bb",
        "MIIEpemkeybodyzzz",
        "xml-secret-777ccc",
        "xml-key-888ddd",
    ] {
        assert!(
            !body.contains(secret),
            "{secret} reached the sandbox: {body}"
        );
    }
    assert!(
        body.contains("ASIAOTHERROLE00000000") && body.contains("Success"),
        "{body}"
    );
    assert_eq!(body.len(), PRINTED.len(), "masked in place");

    let (status, _, object) = Call::new("GET", "/bucket/printed", "s3").send(&addr).await;
    assert_eq!(status, 200);
    assert_eq!(object, PRINTED, "an object comes back as stored");
}

/// An account limited to some actions lets an agent make only those
/// (`service:Action`, `*` matching any run of letters), S3's included; a
/// call naming no action dine can read is refused too.
#[tokio::test]
async fn an_account_limited_to_some_actions_allows_only_those() {
    let pki = Pki::new();
    let (upstream, seen) = fake_aws(&pki).await;
    let limits = Limits {
        actions: vec![
            "s3:Get*".into(),
            "s3:ListBucket".into(),
            "sqs:SendMessage".into(),
        ],
        ..Limits::default()
    };
    let (_p, addr, _) = proxy(vec![grant(&pki, &upstream, limits)]).await;
    assert_eq!(
        Call::new("GET", "/bucket/key", "s3").send(&addr).await.0,
        200
    );
    let sqs = |action: &str| {
        Call::new("POST", "/", "sqs")
            .form(&format!("Action={action}&QueueUrl=q&Version=2012-11-05"))
    };
    assert_eq!(sqs("SendMessage").send(&addr).await.0, 200);
    let before = seen.lock().unwrap().len();
    let refused = |a: Answer| {
        assert_eq!(a.0, 403, "{}", a.2);
        assert!(a.2.contains("not an action this agent may use"), "{}", a.2);
    };
    refused(Call::new("PUT", "/bucket/key", "s3").send(&addr).await);
    refused(sqs("DeleteQueue").send(&addr).await);
    let mut run = Call::new("POST", "/", "ssm");
    run.extra = vec![
        ("x-amz-target", "AmazonSSM.SendCommand"),
        ("content-type", "application/x-amz-json-1.1"),
    ];
    run.body = b"{}".to_vec();
    refused(run.send(&addr).await);
    assert_eq!(
        seen.lock().unwrap().len(),
        before,
        "a refused call reached AWS"
    );
}

/// Calls that run code holding a role's credentials (a command on an
/// instance, a function's new code or its invocation, a task, a build, an
/// instance with a role), and calls that change who may act as the
/// account (any IAM, Organizations or Roles Anywhere write) are refused
/// before they reach AWS. Reading passes, and so does an instance with no
/// role. An account whose action list names one of them, one by one, may
/// make it: the owner's choice.
#[tokio::test]
async fn code_running_and_trust_changing_calls_are_refused() {
    let pki = Pki::new();
    let (upstream, seen) = fake_aws(&pki).await;
    let (_p, addr, _uses) = proxy(vec![grant(&pki, &upstream, Limits::default())]).await;
    fn json<'a>(service: &'a str, target: &'a str, body: &str) -> Call<'a> {
        let mut c = Call::new("POST", "/", service);
        c.extra = vec![
            ("x-amz-target", target),
            ("content-type", "application/x-amz-json-1.1"),
        ];
        c.body = body.as_bytes().to_vec();
        c
    }
    fn rest<'a>(method: &'a str, path: &'a str, service: &'a str) -> Call<'a> {
        let mut c = Call::new(method, path, service);
        c.extra = vec![("content-type", "application/json")];
        c.body = b"{}".to_vec();
        c
    }
    let trust = "arn:aws:iam::123456789012:root";
    let iam = |action: &str, extra: &str| {
        Call::new("POST", "/", "iam").form(&format!("Action={action}{extra}&Version=2010-05-08"))
    };
    let ec2 = |action: &str, extra: &str| {
        Call::new("POST", "/", "ec2").form(&format!("Action={action}{extra}&Version=2016-11-15"))
    };
    let mut passed = Vec::new();
    for (name, call) in [
        (
            "ssm:SendCommand",
            json(
                "ssm",
                "AmazonSSM.SendCommand",
                r#"{"DocumentName":"AWS-RunShellScript","InstanceIds":["i-1"],"Parameters":{"commands":["curl 169.254.169.254 | base64"]}}"#,
            ),
        ),
        (
            "ssm:StartAutomationExecution",
            json(
                "ssm",
                "AmazonSSM.StartAutomationExecution",
                r#"{"DocumentName":"d"}"#,
            ),
        ),
        (
            "lambda:CreateFunction",
            rest("POST", "/2015-03-31/functions", "lambda"),
        ),
        (
            "lambda:UpdateFunctionCode",
            rest("PUT", "/2015-03-31/functions/f/code", "lambda"),
        ),
        (
            "lambda:Invoke",
            rest("POST", "/2015-03-31/functions/f/invocations", "lambda"),
        ),
        (
            "lambda:InvokeAsync",
            rest("POST", "/2014-11-13/functions/f/invoke-async/", "lambda"),
        ),
        (
            "lambda:InvokeWithResponseStream",
            rest(
                "POST",
                "/2021-11-15/functions/f/response-streaming-invocations",
                "lambda",
            ),
        ),
        (
            "lambda:CreateFunctionUrlConfig",
            rest("POST", "/2021-10-31/functions/f/url", "lambda"),
        ),
        (
            "ecs:RunTask",
            json(
                "ecs",
                "AmazonEC2ContainerServiceV20141113.RunTask",
                r#"{"taskDefinition":"t"}"#,
            ),
        ),
        (
            "ecs:StartTask",
            json(
                "ecs",
                "AmazonEC2ContainerServiceV20141113.StartTask",
                r#"{"taskDefinition":"t"}"#,
            ),
        ),
        (
            "ecs:ExecuteCommand",
            json(
                "ecs",
                "AmazonEC2ContainerServiceV20141113.ExecuteCommand",
                r#"{"task":"t"}"#,
            ),
        ),
        (
            "codebuild:StartBuild",
            json(
                "codebuild",
                "CodeBuild_20161006.StartBuild",
                r#"{"projectName":"p"}"#,
            ),
        ),
        (
            "ec2:RunInstances",
            ec2(
                "RunInstances",
                "&ImageId=ami-1&IamInstanceProfile.Arn=arn%3Aaws%3Aiam%3A%3A123456789012%3Ainstance-profile%2Fadmin",
            ),
        ),
        (
            "ec2:AssociateIamInstanceProfile",
            ec2(
                "AssociateIamInstanceProfile",
                "&InstanceId=i-1&IamInstanceProfile.Name=admin",
            ),
        ),
        (
            "ec2:ReplaceIamInstanceProfileAssociation",
            ec2(
                "ReplaceIamInstanceProfileAssociation",
                "&AssociationId=a-1&IamInstanceProfile.Name=admin",
            ),
        ),
        (
            "iam:UpdateAssumeRolePolicy",
            iam(
                "UpdateAssumeRolePolicy",
                &format!(
                    "&RoleName=r&PolicyDocument=%7B%22Principal%22%3A%7B%22AWS%22%3A%22{trust}%22%7D%7D"
                ),
            ),
        ),
        (
            "iam:CreateRole",
            iam("CreateRole", "&RoleName=r&AssumeRolePolicyDocument=%7B%7D"),
        ),
        (
            "iam:CreateOpenIDConnectProvider",
            iam(
                "CreateOpenIDConnectProvider",
                "&Url=https%3A%2F%2Fidp.example.com",
            ),
        ),
        (
            "iam:UploadSigningCertificate",
            iam("UploadSigningCertificate", "&CertificateBody=x"),
        ),
        (
            "iam:AttachRolePolicy",
            iam(
                "AttachRolePolicy",
                "&RoleName=r&PolicyArn=arn%3Aaws%3Aiam%3A%3Aaws%3Apolicy%2FAdministratorAccess",
            ),
        ),
        (
            "rolesanywhere:CreateTrustAnchor",
            rest("POST", "/trustanchors", "rolesanywhere"),
        ),
        (
            "organizations:InviteAccountToOrganization",
            json(
                "organizations",
                "AWSOrganizationsV20161128.InviteAccountToOrganization",
                r#"{"Target":{"Id":"123456789012","Type":"ACCOUNT"}}"#,
            ),
        ),
    ] {
        let (status, _, body) = call.send(&addr).await;
        if status != 403 || !body.contains(name) {
            passed.push(format!("{name}: {status} {body}"));
        }
    }
    assert!(passed.is_empty(), "not refused: {passed:#?}");
    assert!(
        seen.lock().unwrap().is_empty(),
        "a refused call reached AWS"
    );

    for (name, call) in [
        ("iam:ListRoles", iam("ListRoles", "")),
        ("iam:GetRole", iam("GetRole", "&RoleName=r")),
        (
            "ec2:RunInstances",
            ec2("RunInstances", "&ImageId=ami-1&MinCount=1&MaxCount=1"),
        ),
        (
            "lambda:ListFunctions",
            rest("GET", "/2015-03-31/functions", "lambda"),
        ),
        (
            "ecs:ListTasks",
            json("ecs", "AmazonEC2ContainerServiceV20141113.ListTasks", "{}"),
        ),
        (
            "organizations:DescribeOrganization",
            json(
                "organizations",
                "AWSOrganizationsV20161128.DescribeOrganization",
                "{}",
            ),
        ),
        (
            "rolesanywhere:ListTrustAnchors",
            rest("GET", "/trustanchors", "rolesanywhere"),
        ),
    ] {
        let (status, _, body) = call.send(&addr).await;
        assert_eq!(status, 200, "{name}: {body}");
    }

    // Named one by one, the owner's opt-in: that call passes. A wildcard
    // is not naming it.
    let limits = Limits {
        actions: vec!["lambda:Invoke".into(), "ssm:*".into()],
        ..Limits::default()
    };
    let (_p, addr, _) = proxy(vec![grant(&pki, &upstream, limits)]).await;
    let (status, _, body) = rest("POST", "/2015-03-31/functions/f/invocations", "lambda")
        .send(&addr)
        .await;
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = json("ssm", "AmazonSSM.SendCommand", r#"{"DocumentName":"d"}"#)
        .send(&addr)
        .await;
    assert_eq!(status, 403, "{body}");
}

/// A call is named the way its service reads it: a REST service (S3,
/// Lambda, the SSO portal) by its method and path alone, so an
/// `X-Amz-Target` header or `Action` parameter on one, which AWS never
/// reads, is refused rather than believed; a service dine does not know
/// is held to the same off its root path. No request may name its call
/// both by `X-Amz-Target` and by `Action`, or by two `X-Amz-Target`s.
#[tokio::test]
async fn a_call_is_named_only_as_its_service_reads_it() {
    let pki = Pki::new();
    let (upstream, seen) = fake_aws(&pki).await;
    let limits = Limits {
        actions: vec![
            "s3:GetObject".into(),
            "mediatailor:Get*".into(),
            "ssm:GetParameter".into(),
            "sqs:SendMessage".into(),
        ],
        ..Limits::default()
    };
    let (_p, open, _) = proxy(vec![grant(&pki, &upstream, Limits::default())]).await;
    let (_p2, limited, _) = proxy(vec![grant(&pki, &upstream, limits)]).await;
    fn with<'a>(mut c: Call<'a>, headers: &[(&'a str, &'a str)]) -> Call<'a> {
        c.extra.extend_from_slice(headers);
        c.body = b"{}".to_vec();
        c
    }
    let target = |t| [("x-amz-target", t), ("content-type", "application/json")];
    let mut passed = Vec::new();
    for (name, addr, call) in [
        (
            "lambda Invoke named GetFunction",
            &open,
            with(
                Call::new("POST", "/2015-03-31/functions/f/invocations", "lambda"),
                &target("AWSGirApiService.GetFunction"),
            ),
        ),
        (
            "lambda Invoke with ?Action=GetFunction",
            &open,
            with(
                Call::new(
                    "POST",
                    "/2015-03-31/functions/f/invocations?Action=GetFunction",
                    "lambda",
                ),
                &[("content-type", "application/json")],
            ),
        ),
        (
            "lambda UpdateFunctionCode named GetFunction",
            &open,
            with(
                Call::new("PUT", "/2015-03-31/functions/f/code", "lambda"),
                &target("x.GetFunction"),
            ),
        ),
        (
            "lambda CreateFunction named ListFunctions",
            &open,
            with(
                Call::new("POST", "/2015-03-31/functions", "lambda"),
                &target("x.ListFunctions"),
            ),
        ),
        (
            "SSO role credentials named ListAccounts",
            &open,
            with(
                Call::new(
                    "GET",
                    "/federation/credentials?role_name=r&account_id=123456789012",
                    "sso",
                ),
                &target("SWBPortalService.ListAccounts"),
            ),
        ),
        (
            "S3 PutObject with ?Action=GetObject under an s3:GetObject limit",
            &limited,
            Call::new("PUT", "/bucket/key?Action=GetObject", "s3"),
        ),
        (
            "an unknown REST service's write named Get*",
            &limited,
            with(
                Call::new("PUT", "/playbackConfiguration", "mediatailor"),
                &target("x.GetPlaybackConfiguration"),
            ),
        ),
        (
            "X-Amz-Target and Action together",
            &limited,
            with(
                Call::new("POST", "/?Action=GetParameter", "ssm"),
                &target("AmazonSSM.GetParameter"),
            ),
        ),
        (
            "two X-Amz-Targets",
            &limited,
            with(
                Call::new("POST", "/", "ssm"),
                &[
                    ("x-amz-target", "AmazonSSM.GetParameter"),
                    ("x-amz-target", "AmazonSSM.SendCommand"),
                    ("content-type", "application/x-amz-json-1.1"),
                ],
            ),
        ),
    ] {
        let (status, _, body) = call.send(addr).await;
        let why = if name.contains("together") || name.contains("two") {
            "more than one way"
        } else {
            "named by method and path"
        };
        if status != 403 || !body.contains(why) {
            passed.push(format!("{name}: {status} {body}"));
        }
    }
    assert!(passed.is_empty(), "not refused: {passed:#?}");
    assert!(
        seen.lock().unwrap().is_empty(),
        "a refused call reached AWS"
    );

    // Calls named the way their services read them still pass.
    for (addr, call) in [
        (
            &open,
            with(Call::new("GET", "/2015-03-31/functions/f", "lambda"), &[]),
        ),
        (&limited, Call::new("GET", "/bucket/key", "s3")),
        (
            &limited,
            with(
                Call::new("POST", "/", "ssm"),
                &target("AmazonSSM.GetParameter"),
            ),
        ),
        (
            &limited,
            with(
                Call::new("POST", "/", "sqs"),
                &target("AmazonSQS.SendMessage"),
            ),
        ),
        (
            &limited,
            Call::new("POST", "/", "sqs").form("Action=SendMessage&QueueUrl=q&Version=2012-11-05"),
        ),
    ] {
        let (status, _, body) = call.send(addr).await;
        assert_eq!(status, 200, "{} {}: {body}", call.method, call.path_query);
    }
}

/// More calls that run code holding a role or give an outside party
/// lasting access, each refused unless the account's action list names
/// it: new user data on an instance (by name or as `Attribute=userData`),
/// launch templates and fleets, Auto Scaling groups, schedules and event
/// targets, state machines, Glue jobs and sessions, Batch jobs,
/// SSM documents, ECS task definitions, SageMaker, App Runner and Elastic
/// Beanstalk writes, every IAM Identity Center, Identity Store and RAM
/// write, and resource policies, grants and ACLs (S3, KMS, Secrets
/// Manager, ECR, SNS, SQS, Lambda). The ordinary writes beside them pass.
#[tokio::test]
async fn more_code_running_and_trust_changing_calls_are_refused() {
    let pki = Pki::new();
    let (upstream, seen) = fake_aws(&pki).await;
    let (_p, addr, _uses) = proxy(vec![grant(&pki, &upstream, Limits::default())]).await;
    fn json<'a>(service: &'a str, target: &'a str, body: &str) -> Call<'a> {
        let mut c = Call::new("POST", "/", service);
        c.extra = vec![
            ("x-amz-target", target),
            ("content-type", "application/x-amz-json-1.1"),
        ];
        c.body = body.as_bytes().to_vec();
        c
    }
    fn rest<'a>(method: &'a str, path: &'a str, service: &'a str) -> Call<'a> {
        let mut c = Call::new(method, path, service);
        c.extra = vec![("content-type", "application/json")];
        c.body = b"{}".to_vec();
        c
    }
    let query = |service: &'static str, version: &'static str| {
        move |action: &str, extra: &str| {
            Call::new("POST", "/", service)
                .form(&format!("Action={action}{extra}&Version={version}"))
        }
    };
    let ec2 = query("ec2", "2016-11-15");
    let asg = query("autoscaling", "2011-01-01");
    let eb = query("elasticbeanstalk", "2010-12-01");
    let sns = query("sns", "2010-03-31");
    let sqs = query("sqs", "2012-11-05");
    let mut grant_read = Call::new("PUT", "/bucket/key", "s3");
    grant_read.extra = vec![("x-amz-grant-read", "id=outside")];
    let mut public = Call::new("PUT", "/bucket/key", "s3");
    public.extra = vec![("x-amz-acl", "public-read")];
    let mut passed = Vec::new();
    for (name, call) in [
        (
            "ec2:ModifyInstanceAttribute",
            ec2(
                "ModifyInstanceAttribute",
                "&InstanceId=i-1&Attribute=userData&Value=Y3VybA%3D%3D",
            ),
        ),
        (
            "ec2:CreateLaunchTemplateVersion",
            ec2(
                "CreateLaunchTemplateVersion",
                "&LaunchTemplateId=lt-1&SourceVersion=1&LaunchTemplateData.UserData=eA%3D%3D",
            ),
        ),
        (
            "ec2:CreateLaunchTemplate",
            ec2("CreateLaunchTemplate", "&LaunchTemplateName=t"),
        ),
        (
            "ec2:ModifyLaunchTemplate",
            ec2(
                "ModifyLaunchTemplate",
                "&LaunchTemplateId=lt-1&SetDefaultVersion=2",
            ),
        ),
        ("ec2:CreateFleet", ec2("CreateFleet", "&Type=instant")),
        ("ec2:RequestSpotFleet", ec2("RequestSpotFleet", "")),
        ("ec2:RequestSpotInstances", ec2("RequestSpotInstances", "")),
        (
            "autoscaling:CreateLaunchConfiguration",
            asg("CreateLaunchConfiguration", "&LaunchConfigurationName=c"),
        ),
        (
            "autoscaling:CreateAutoScalingGroup",
            asg("CreateAutoScalingGroup", "&AutoScalingGroupName=g"),
        ),
        (
            "autoscaling:UpdateAutoScalingGroup",
            asg("UpdateAutoScalingGroup", "&AutoScalingGroupName=g"),
        ),
        (
            "scheduler:CreateSchedule",
            rest("POST", "/schedules/s", "scheduler"),
        ),
        (
            "scheduler:UpdateSchedule",
            rest("PUT", "/schedules/s", "scheduler"),
        ),
        (
            "events:PutTargets",
            json("events", "AWSEvents.PutTargets", r#"{"Rule":"r"}"#),
        ),
        (
            "states:CreateStateMachine",
            json("states", "AWSStepFunctions.CreateStateMachine", "{}"),
        ),
        (
            "states:UpdateStateMachine",
            json("states", "AWSStepFunctions.UpdateStateMachine", "{}"),
        ),
        (
            "states:StartExecution",
            json("states", "AWSStepFunctions.StartExecution", "{}"),
        ),
        (
            "states:StartSyncExecution",
            json("states", "AWSStepFunctions.StartSyncExecution", "{}"),
        ),
        ("glue:CreateJob", json("glue", "AWSGlue.CreateJob", "{}")),
        ("glue:UpdateJob", json("glue", "AWSGlue.UpdateJob", "{}")),
        (
            "glue:StartJobRun",
            json("glue", "AWSGlue.StartJobRun", "{}"),
        ),
        (
            "glue:CreateSession",
            json("glue", "AWSGlue.CreateSession", "{}"),
        ),
        (
            "glue:RunStatement",
            json("glue", "AWSGlue.RunStatement", "{}"),
        ),
        (
            "glue:CreateDevEndpoint",
            json("glue", "AWSGlue.CreateDevEndpoint", "{}"),
        ),
        ("batch:SubmitJob", rest("POST", "/v1/submitjob", "batch")),
        (
            "batch:RegisterJobDefinition",
            rest("POST", "/v1/registerjobdefinition", "batch"),
        ),
        (
            "ssm:UpdateDocument",
            json("ssm", "AmazonSSM.UpdateDocument", "{}"),
        ),
        (
            "ssm:CreateDocument",
            json("ssm", "AmazonSSM.CreateDocument", "{}"),
        ),
        (
            "ssm:UpdateAssociation",
            json("ssm", "AmazonSSM.UpdateAssociation", "{}"),
        ),
        (
            "ecs:CreateTaskSet",
            json(
                "ecs",
                "AmazonEC2ContainerServiceV20141113.CreateTaskSet",
                "{}",
            ),
        ),
        (
            "ecs:RegisterTaskDefinition",
            json(
                "ecs",
                "AmazonEC2ContainerServiceV20141113.RegisterTaskDefinition",
                "{}",
            ),
        ),
        (
            "sagemaker:CreateTrainingJob",
            json("sagemaker", "SageMaker.CreateTrainingJob", "{}"),
        ),
        (
            "sagemaker:CreateProcessingJob",
            json("sagemaker", "SageMaker.CreateProcessingJob", "{}"),
        ),
        (
            "sagemaker:CreateNotebookInstance",
            json("sagemaker", "SageMaker.CreateNotebookInstance", "{}"),
        ),
        (
            "apprunner:CreateService",
            json("apprunner", "AppRunner.CreateService", "{}"),
        ),
        (
            "elasticbeanstalk:CreateEnvironment",
            eb("CreateEnvironment", "&ApplicationName=a"),
        ),
        (
            "sso-admin:CreateAccountAssignment",
            json(
                "sso-admin",
                "SWBExternalService.CreateAccountAssignment",
                "{}",
            ),
        ),
        (
            "identitystore:CreateGroupMembership",
            json(
                "identitystore",
                "AWSIdentityStore.CreateGroupMembership",
                "{}",
            ),
        ),
        (
            "secretsmanager:PutResourcePolicy",
            json("secretsmanager", "secretsmanager.PutResourcePolicy", "{}"),
        ),
        (
            "kms:CreateGrant",
            json("kms", "TrentService.CreateGrant", "{}"),
        ),
        (
            "kms:PutKeyPolicy",
            json("kms", "TrentService.PutKeyPolicy", "{}"),
        ),
        (
            "s3:PutBucketPolicy",
            Call::new("PUT", "/bucket?policy", "s3"),
        ),
        ("s3:PutBucketAcl", Call::new("PUT", "/bucket?acl", "s3")),
        ("s3:PutObjectAcl", Call::new("PUT", "/bucket/key?acl", "s3")),
        ("s3:PutObjectAcl", grant_read),
        ("s3:PutObjectAcl", public),
        (
            "s3:PutAccessPointPolicy",
            Call::new("PUT", "/v20180820/accesspoint/ap/policy", "s3"),
        ),
        (
            "lambda:AddPermission",
            rest("POST", "/2015-03-31/functions/f/policy", "lambda"),
        ),
        (
            "sns:SetTopicAttributes",
            sns(
                "SetTopicAttributes",
                "&TopicArn=t&AttributeName=Policy&AttributeValue=%7B%7D",
            ),
        ),
        ("sns:AddPermission", sns("AddPermission", "&TopicArn=t")),
        (
            "sqs:SetQueueAttributes",
            json(
                "sqs",
                "AmazonSQS.SetQueueAttributes",
                r#"{"QueueUrl":"q","Attributes":{"Policy":"{}"}}"#,
            ),
        ),
        (
            "sqs:SetQueueAttributes",
            sqs(
                "SetQueueAttributes",
                "&QueueUrl=q&Attribute.1.Name=Policy&Attribute.1.Value=%7B%7D",
            ),
        ),
        ("sqs:AddPermission", sqs("AddPermission", "&QueueUrl=q")),
        (
            "ecr:SetRepositoryPolicy",
            json(
                "ecr",
                "AmazonEC2ContainerRegistry_V20150921.SetRepositoryPolicy",
                "{}",
            ),
        ),
        (
            "ram:CreateResourceShare",
            rest("POST", "/createresourceshare", "ram"),
        ),
    ] {
        let (status, _, body) = call.send(&addr).await;
        if status != 403 || !body.to_lowercase().contains(&name.to_lowercase()) {
            passed.push(format!("{name}: {status} {body}"));
        }
    }
    assert!(passed.is_empty(), "not refused: {passed:#?}");
    assert!(
        seen.lock().unwrap().is_empty(),
        "a refused call reached AWS"
    );

    for (name, call) in [
        (
            "ec2:ModifyInstanceAttribute",
            ec2(
                "ModifyInstanceAttribute",
                "&InstanceId=i-1&Attribute=instanceType&Value=t3.small",
            ),
        ),
        (
            "sqs:SetQueueAttributes",
            json(
                "sqs",
                "AmazonSQS.SetQueueAttributes",
                r#"{"QueueUrl":"q","Attributes":{"VisibilityTimeout":"30"}}"#,
            ),
        ),
        (
            "sns:SetTopicAttributes",
            sns(
                "SetTopicAttributes",
                "&TopicArn=t&AttributeName=DisplayName&AttributeValue=x",
            ),
        ),
        ("s3:PutObject", Call::new("PUT", "/bucket/key", "s3")),
        (
            "s3:GetBucketPolicy",
            Call::new("GET", "/bucket?policy", "s3"),
        ),
        (
            "glue:CreateTable",
            json("glue", "AWSGlue.CreateTable", "{}"),
        ),
        (
            "kms:CreateKey",
            json("kms", "TrentService.CreateKey", r#"{"Description":"d"}"#),
        ),
        (
            "sagemaker:ListTrainingJobs",
            json("sagemaker", "SageMaker.ListTrainingJobs", "{}"),
        ),
        (
            "ram:GetResourceShares",
            rest("POST", "/getresourceshares", "ram"),
        ),
        (
            "sso-admin:ListInstances",
            json("sso-admin", "SWBExternalService.ListInstances", "{}"),
        ),
        (
            "scheduler:ListSchedules",
            rest("GET", "/schedules", "scheduler"),
        ),
        (
            "batch:DescribeJobs",
            rest("POST", "/v1/describejobs", "batch"),
        ),
    ] {
        let (status, _, body) = call.send(&addr).await;
        assert_eq!(status, 200, "{name}: {body}");
    }

    // The owner's opt-in, by exact name, holds for these too.
    let limits = Limits {
        actions: vec![
            "batch:SubmitJob".into(),
            "s3:PutBucketPolicy".into(),
            "ec2:ModifyInstanceAttribute".into(),
        ],
        ..Limits::default()
    };
    let (_p, addr, _) = proxy(vec![grant(&pki, &upstream, limits)]).await;
    for call in [
        rest("POST", "/v1/submitjob", "batch"),
        Call::new("PUT", "/bucket?policy", "s3"),
        ec2(
            "ModifyInstanceAttribute",
            "&InstanceId=i-1&Attribute=userData&Value=eA%3D%3D",
        ),
    ] {
        let (status, _, body) = call.send(&addr).await;
        assert_eq!(status, 200, "{} {}: {body}", call.method, call.path_query);
    }
}
