use super::*;
use dine_proto::netaudit::NetQuery;

fn tmp() -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "egress-test-{}-{}",
        std::process::id(),
        getrandom::u64().unwrap()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A sandbox address no other test uses.
fn addr() -> Ipv4Addr {
    let n = getrandom::u32().unwrap();
    Ipv4Addr::new(NET[0], NET[1], 128 | (n >> 8) as u8 & 0x7f, n as u8 | 1)
}

struct Setup {
    egress: Arc<Egress>,
    log: Writer,
    dir: PathBuf,
    entry: Entry,
}

impl Setup {
    fn new(upstreams: Vec<SocketAddr>) -> Setup {
        Setup::with(upstreams, None, Vec::new(), Vec::new())
    }

    fn with(
        upstreams: Vec<SocketAddr>,
        keys: Option<Arc<mitm::Keys>>,
        mitm: Vec<String>,
        creds: Vec<CredTag>,
    ) -> Setup {
        let dir = tmp();
        let log = Writer::start(&dir, "egress", netlog::Opts::default()).unwrap();
        let egress = Egress::new(log.clone(), upstreams, keys);
        let entry = Entry {
            sandbox: "abcd1234".into(),
            owner: "alice@example.com".into(),
            addr: addr(),
            mitm,
            creds,
            allow: None,
            deny: Vec::new(),
            transparent: false,
        };
        egress.apply(&Registry {
            sandboxes: vec![entry.clone()],
        });
        Setup {
            egress,
            log,
            dir,
            entry,
        }
    }

    fn records(&self) -> Vec<Record> {
        self.log.flush();
        netlog::read(&self.dir, &NetQuery::default(), |r| !r.is_meta()).records
    }

    /// The log's files as they are on disk, every byte.
    fn raw(&self) -> String {
        self.log.flush();
        std::fs::read_dir(&self.dir)
            .unwrap()
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .collect()
    }

    fn socks(&self) -> SocketAddr {
        SocketAddr::new(self.entry.addr.into(), SOCKS_PORT)
    }
}

async fn echo_tcp() -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    a
}

/// Opens a SOCKS5 CONNECT to `dst` through `proxy`; the reply code and the
/// stream.
async fn socks_connect(proxy: SocketAddr, dst: SocketAddr) -> (u8, TcpStream) {
    let mut s = TcpStream::connect(proxy).await.unwrap();
    s.write_all(&[5, 1, 0]).await.unwrap();
    let mut m = [0u8; 2];
    s.read_exact(&mut m).await.unwrap();
    assert_eq!(m, [5, 0]);
    let mut req = vec![5, 1, 0];
    req.extend_from_slice(&socks_reply(0, Some(dst))[3..]);
    s.write_all(&req).await.unwrap();
    let mut rep = [0u8; 10];
    s.read_exact(&mut rep).await.unwrap();
    (rep[1], s)
}

async fn until<T>(mut f: impl FnMut() -> Option<T>) -> T {
    for _ in 0..200 {
        if let Some(t) = f() {
            return t;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("never happened");
}

fn closes(recs: &[Record]) -> Vec<&Record> {
    recs.iter()
        .filter(|r| {
            matches!(
                r.ev,
                Event::Conn {
                    phase: Phase::Close,
                    ..
                }
            )
        })
        .collect()
}

#[tokio::test]
async fn a_connection_is_logged_with_its_sandbox_name_and_bytes() {
    let s = Setup::new(vec![]);
    let echo = echo_tcp().await;
    let (code, mut c) = socks_connect(s.socks(), echo).await;
    assert_eq!(code, 0);
    let hello = peek::tests::client_hello("api.github.com");
    c.write_all(&hello).await.unwrap();
    let mut back = vec![0u8; hello.len()];
    c.read_exact(&mut back).await.unwrap();
    assert_eq!(back, hello);
    drop(c);
    let recs = until(|| {
        let r = s.records();
        (closes(&r).len() == 1).then_some(r)
    })
    .await;
    let close = closes(&recs)[0];
    assert_eq!(close.sandbox, "abcd1234");
    assert_eq!(close.owner, "alice@example.com");
    match &close.ev {
        Event::Conn {
            up,
            down,
            host,
            host_from,
            app,
            dst_port,
            dst_ip,
            proto,
            ..
        } => {
            assert_eq!((*up, *down), (hello.len() as u64, hello.len() as u64));
            assert_eq!(host.as_deref(), Some("api.github.com"));
            assert_eq!(*host_from, Some(HostFrom::Sni));
            assert_eq!(*app, Some(App::Tls));
            assert_eq!((dst_ip.as_str(), *dst_port), ("127.0.0.1", echo.port()));
            assert_eq!(*proto, Proto::Tcp);
        }
        _ => unreachable!(),
    }
    assert!(recs.iter().any(|r| matches!(
        r.ev,
        Event::Conn {
            phase: Phase::Open,
            ..
        }
    )));
}

#[tokio::test]
async fn a_failed_dial_is_refused_and_logged() {
    let s = Setup::new(vec![]);
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let (code, _c) = socks_connect(s.socks(), closed).await;
    assert_eq!(code, 5, "connection refused");
    let recs = until(|| {
        let r = s.records();
        (closes(&r).len() == 1).then_some(r)
    })
    .await;
    let Event::Conn { error, .. } = &closes(&recs)[0].ev else {
        unreachable!()
    };
    assert!(
        error.as_deref().is_some_and(|e| e.starts_with("dial")),
        "{error:?}"
    );
}

/// A resolver that answers every A question with 127.0.0.1.
async fn fake_resolver() -> SocketAddr {
    let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let a = s.local_addr().unwrap();
    tokio::spawn(async move {
        let mut b = vec![0u8; 4096];
        loop {
            let (n, from) = s.recv_from(&mut b).await.unwrap();
            let ans = dns::tests::answer(&b[..n], Ipv4Addr::LOCALHOST);
            s.send_to(&ans, from).await.unwrap();
        }
    });
    a
}

/// Asks `q` as `dine-guest dns` does: over TCP to the relay, through the
/// proxy.
async fn ask_relay(s: &Setup, q: &[u8]) -> Vec<u8> {
    let (code, mut c) = socks_connect(s.socks(), dns_relay()).await;
    assert_eq!(code, 0);
    let mut out = (q.len() as u16).to_be_bytes().to_vec();
    out.extend_from_slice(q);
    c.write_all(&out).await.unwrap();
    let mut len = [0u8; 2];
    tokio::time::timeout(Duration::from_secs(10), c.read_exact(&mut len))
        .await
        .unwrap()
        .unwrap();
    let mut a = vec![0u8; u16::from_be_bytes(len) as usize];
    c.read_exact(&mut a).await.unwrap();
    a
}

#[tokio::test]
async fn dns_is_answered_logged_and_names_the_connections_after_it() {
    let s = Setup::new(vec![fake_resolver().await]);
    let q = dns::tests::query(9, "svc.example.com", 1);
    let a = dns::parse(&ask_relay(&s, &q).await).unwrap();
    assert_eq!(a.addrs, vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    let echo = echo_tcp().await;
    let (_, mut conn) = socks_connect(s.socks(), echo).await;
    conn.write_all(b"\x00hello").await.unwrap();
    let mut back = [0u8; 6];
    conn.read_exact(&mut back).await.unwrap();
    drop(conn);
    let recs = until(|| {
        let r = s.records();
        (closes(&r).len() == 1).then_some(r)
    })
    .await;
    let dns = recs
        .iter()
        .find_map(|r| match &r.ev {
            Event::Dns {
                qname,
                rcode,
                answers,
                ..
            } => Some((qname.clone(), rcode.clone(), answers.clone())),
            _ => None,
        })
        .unwrap();
    assert_eq!(dns.0, "svc.example.com");
    assert_eq!(dns.1, "NOERROR");
    assert!(dns.2.contains(&"127.0.0.1".to_string()));
    let Event::Conn {
        host,
        host_from,
        app,
        ..
    } = &closes(&recs)[0].ev
    else {
        unreachable!()
    };
    assert_eq!(host.as_deref(), Some("svc.example.com"));
    assert_eq!(*host_from, Some(HostFrom::Dns));
    assert_eq!(*app, Some(App::Other));
}

#[tokio::test]
async fn a_dns_question_no_resolver_answers_is_logged_as_a_timeout() {
    let dead = {
        let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        s.local_addr().unwrap()
    };
    let s = Setup::new(vec![dead]);
    let q = dns::tests::query(3, "gone.example", 1);
    assert_eq!(
        dns::parse(&ask_relay(&s, &q).await).unwrap().rcode,
        "SERVFAIL"
    );
    let recs = s.records();
    assert!(recs.iter().any(|r| matches!(&r.ev,
        Event::Dns { rcode, qname, .. } if rcode == "timeout" && qname == "gone.example")));
}

#[tokio::test]
async fn a_udp_flow_is_relayed_and_logged() {
    let s = Setup::new(vec![]);
    let echo = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let echo_at = echo.local_addr().unwrap();
    tokio::spawn(async move {
        let mut b = vec![0u8; 2048];
        loop {
            let (n, from) = echo.recv_from(&mut b).await.unwrap();
            echo.send_to(&b[..n], from).await.unwrap();
        }
    });
    let mut ctl = TcpStream::connect(s.socks()).await.unwrap();
    ctl.write_all(&[5, 1, 0]).await.unwrap();
    let mut m = [0u8; 2];
    ctl.read_exact(&mut m).await.unwrap();
    ctl.write_all(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 0])
        .await
        .unwrap();
    let mut rep = [0u8; 10];
    ctl.read_exact(&mut rep).await.unwrap();
    assert_eq!(rep[1], 0);
    let relay = SocketAddr::new(
        Ipv4Addr::new(rep[4], rep[5], rep[6], rep[7]).into(),
        u16::from_be_bytes([rep[8], rep[9]]),
    );
    let c = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    c.send_to(&udp_wrap(echo_at, b"ping"), relay).await.unwrap();
    let mut b = vec![0u8; 2048];
    let (n, _) = tokio::time::timeout(Duration::from_secs(5), c.recv_from(&mut b))
        .await
        .unwrap()
        .unwrap();
    let (from, payload) = udp_unwrap(&b[..n]).unwrap();
    assert_eq!((from, payload), (Dst::Addr(echo_at), &b"ping"[..]));
    drop(ctl);
    let recs = until(|| {
        let r = s.records();
        (closes(&r).len() == 1).then_some(r)
    })
    .await;
    let Event::Conn {
        proto,
        up,
        down,
        dst_port,
        ..
    } = &closes(&recs)[0].ev
    else {
        unreachable!()
    };
    assert_eq!(
        (*proto, *up, *down, *dst_port),
        (Proto::Udp, 4, 4, echo_at.port())
    );
}

#[tokio::test]
async fn a_planted_secret_never_reaches_the_log() {
    const SECRET: &str = "ghp_PLANTEDsecret0123456789abcdefXYZ";
    let s = Setup::new(vec![fake_resolver().await]);
    let echo = echo_tcp().await;
    let req = format!(
        "POST /repos/o/r/issues?access_token={SECRET}&page=2 HTTP/1.1\r\n\
         Host: api.github.com\r\n\
         Authorization: Bearer {SECRET}\r\n\
         Cookie: session={SECRET}\r\n\
         X-Api-Key: {SECRET}\r\n\
         Content-Length: {}\r\n\r\n{{\"token\":\"{SECRET}\"}}",
        SECRET.len() + 13
    );
    let (_, mut c) = socks_connect(s.socks(), echo).await;
    c.write_all(req.as_bytes()).await.unwrap();
    let mut back = vec![0u8; req.len()];
    c.read_exact(&mut back).await.unwrap();
    drop(c);
    until(|| (closes(&s.records()).len() == 1).then_some(())).await;
    let raw = s.raw();
    assert!(raw.contains("api.github.com"), "the call is there");
    assert!(!raw.contains(SECRET), "the secret is not");
    assert!(!raw.contains("PLANTED"));
}

#[tokio::test]
async fn a_sandbox_no_longer_listed_loses_its_listener() {
    let s = Setup::new(vec![]);
    assert!(TcpStream::connect(s.socks()).await.is_ok());
    s.egress.apply(&Registry::default());
    until(|| {
        let a = s.socks();
        std::net::TcpStream::connect_timeout(&a, Duration::from_millis(100))
            .is_err()
            .then_some(())
    })
    .await;
}

#[test]
fn msb_is_given_the_sandbox_proxy_with_its_own_settings_kept() {
    let data = tmp();
    let base = data.join("config.json");
    std::fs::write(&base, r#"{"version":1,"sandbox_defaults":{"cpus":4}}"#).unwrap();
    let p = msb_config(&data, Some(&base), "abcd1234", Ipv4Addr::new(127, 77, 0, 3)).unwrap();
    let cfg: serde_json::Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
    assert_eq!(cfg["version"], 1);
    assert_eq!(cfg["sandbox_defaults"]["cpus"], 4);
    assert_eq!(
        cfg["sandbox_defaults"]["outbound_proxy"],
        serde_json::json!({"protocol": "socks5", "address": "127.77.0.3:7454"})
    );
    // No config of msb's own: the proxy alone.
    let p = msb_config(
        &data,
        Some(&data.join("none.json")),
        "abcd1234",
        Ipv4Addr::new(127, 77, 0, 3),
    )
    .unwrap();
    let cfg: serde_json::Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
    assert_eq!(cfg.as_object().unwrap().len(), 1);
}

#[test]
fn each_sandbox_keeps_its_own_address() {
    let mut r = Registry::default();
    let a = r.addr_for("aaaa0000", "owner");
    let b = r.addr_for("bbbb0000", "bob@example.com");
    assert_ne!(a, b);
    assert_eq!(r.addr_for("aaaa0000", "owner"), a, "the same one each time");
    assert_eq!(a.octets()[..2], NET);
    r.sandboxes.retain(|e| e.sandbox != "aaaa0000");
    let c = r.addr_for("cccc0000", "owner");
    assert_eq!(c, a, "a freed address is used again");
}

/// A host serving HTTPS for `name` with a certificate of a CA of its own:
/// it answers 201 and what it was sent. The client config trusts that CA.
async fn https_host(name: &str) -> (SocketAddr, rustls::ClientConfig) {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca, ca_key);
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec![name.to_string()])
        .unwrap()
        .signed_by(&key, &issuer)
        .unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (s, _) = l.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(s).await else {
                    return;
                };
                let svc = hyper::service::service_fn(
                    |req: hyper::Request<hyper::body::Incoming>| async move {
                        use http_body_util::BodyExt;
                        let body = req.into_body().collect().await.unwrap().to_bytes();
                        Ok::<_, std::convert::Infallible>(
                            hyper::Response::builder()
                                .status(201)
                                .body(http_body_util::Full::new(body))
                                .unwrap(),
                        )
                    },
                );
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(tls), svc)
                    .await;
            });
        }
    });
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca_cert.der().clone()).unwrap();
    let client = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    (at, client)
}

/// What msb does for a host it swaps a credential in for: its own TLS to
/// the host, through the proxy, the real value in a header, and a planted
/// secret wherever else a request can carry one. The proxy reads the
/// request (method, path, status, size, the credential by name) and the
/// log holds none of the secrets.
#[tokio::test]
async fn https_with_a_swapped_credential_is_read_and_no_secret_reaches_the_log() {
    const REAL: &str = "ghp_REALvalue0123456789abcdefABCDEF01";
    const PLANTED: &str = "PLANTEDsecret9876543210zyxwvuQPONML";
    let host = "api.example.test";
    let (upstream, trusts_host) = https_host(host).await;
    let (keys, material) = mitm::tests::keys();
    let keys = Arc::new(keys.with_upstream(trusts_host));
    let s = Setup::with(
        vec![],
        Some(keys.clone()),
        vec![host.into()],
        vec![CredTag {
            name: "github".into(),
            tag: keys.tag(REAL.as_bytes()),
        }],
    );
    // msb trusts the proxy's CA (dined puts it in SSL_CERT_FILE).
    let mut roots = rustls::RootCertStore::empty();
    let der = data_encoding::BASE64
        .decode(material.ca_cert.as_bytes())
        .unwrap();
    roots
        .add(rustls::pki_types::CertificateDer::from(der))
        .unwrap();
    let msb_tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    s.egress.mitm_port.store(upstream.port(), Ordering::Relaxed);
    let (code, tcp) = socks_connect(s.socks(), upstream).await;
    assert_eq!(code, 0);
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(msb_tls))
        .connect(rustls::pki_types::ServerName::try_from(host).unwrap(), tcp)
        .await
        .expect("msb trusts the proxy's certificate for the host");
    let body = format!("{{\"token\":\"{PLANTED}\"}}");
    let req = format!(
        "POST /repos/o/r/issues?access_token={PLANTED}&page=2 HTTP/1.1\r\n\
         Host: {host}\r\n\
         Authorization: Bearer {REAL}\r\n\
         Cookie: session={PLANTED}\r\n\
         X-Other: {PLANTED}\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    tls.write_all(req.as_bytes()).await.unwrap();
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    while !String::from_utf8_lossy(&got).contains(PLANTED) {
        let n = tokio::time::timeout(Duration::from_secs(10), tls.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert!(
            n > 0,
            "the host answered: {}",
            String::from_utf8_lossy(&got)
        );
        got.extend_from_slice(&buf[..n]);
    }
    assert!(String::from_utf8_lossy(&got).starts_with("HTTP/1.1 201"));
    drop(tls);
    let recs = until(|| {
        let r = s.records();
        (closes(&r).len() == 1).then_some(r)
    })
    .await;
    let http = recs
        .iter()
        .find_map(|r| match &r.ev {
            Event::Http {
                method,
                path,
                status,
                credential,
                up,
                down,
                host,
                via,
                ..
            } => Some((
                method.clone(),
                path.clone(),
                *status,
                credential.clone(),
                *up,
                *down,
                host.clone(),
                via.clone(),
            )),
            _ => None,
        })
        .expect("the request is logged");
    assert_eq!(http.0, "POST");
    assert_eq!(http.1, "/repos/o/r/issues?access_token=…&page=…");
    assert_eq!(http.2, Some(201));
    assert_eq!(http.3.as_deref(), Some("github"), "the credential, by name");
    assert_eq!((http.4, http.5), (body.len() as u64, body.len() as u64));
    assert_eq!((http.6.as_str(), http.7.as_str()), (host, "egress"));
    let raw = s.raw();
    assert!(!raw.contains(REAL), "no credential value");
    assert!(!raw.contains(PLANTED), "no planted secret");
    assert!(!raw.contains("PLANTED"));
}

/// What the proxy costs, against a direct connection on this machine:
/// connect plus a 64-byte round trip (the median of 200), and the rate of
/// a 512 MiB download. Run by hand: `cargo test --release -p dine --lib
/// egress::tests::overhead -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn overhead() {
    let s = Setup::new(vec![]);
    let echo = echo_tcp().await;
    let bulk = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a = l.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut c, _) = l.accept().await.unwrap();
                tokio::spawn(async move {
                    let chunk = vec![7u8; 1 << 20];
                    for _ in 0..512 {
                        if c.write_all(&chunk).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        a
    };
    let median = |mut v: Vec<f64>| {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        v[v.len() / 2]
    };
    let mut direct = Vec::new();
    let mut proxied = Vec::new();
    for _ in 0..200 {
        let t = Instant::now();
        let mut c = TcpStream::connect(echo).await.unwrap();
        c.write_all(&[1u8; 64]).await.unwrap();
        c.read_exact(&mut [0u8; 64]).await.unwrap();
        direct.push(t.elapsed().as_secs_f64() * 1e6);
        let t = Instant::now();
        let (_, mut c) = socks_connect(s.socks(), echo).await;
        c.write_all(&[1u8; 64]).await.unwrap();
        c.read_exact(&mut [0u8; 64]).await.unwrap();
        proxied.push(t.elapsed().as_secs_f64() * 1e6);
    }
    let rate = |mut c: TcpStream| async move {
        let t = Instant::now();
        let mut buf = vec![0u8; 1 << 20];
        let mut n = 0usize;
        loop {
            match c.read(&mut buf).await.unwrap() {
                0 => break,
                k => n += k,
            }
        }
        n as f64 / (1 << 20) as f64 / t.elapsed().as_secs_f64()
    };
    let d = rate(TcpStream::connect(bulk).await.unwrap()).await;
    let p = rate(socks_connect(s.socks(), bulk).await.1).await;
    println!(
        "connect+round trip: direct {:.0} us, through the proxy {:.0} us; download: direct {d:.0} MiB/s, through the proxy {p:.0} MiB/s; records lost {}",
        median(direct),
        median(proxied),
        s.log.lost()
    );
}

/// Never again an unlogged way out on gVisor: with the audit on, nothing a
/// sandbox sends is forwarded; its TCP and DNS go to the egress proxy on
/// the host end of its link, whose ports the host lets through, and the
/// proxy itself refuses what the firewall would have dropped.
#[test]
fn on_gvisor_the_firewall_sends_everything_to_the_proxy() {
    let (chain, extra) = crate::gvisor::firewall_rules(true);
    let last = chain.last().unwrap();
    assert_eq!(last[last.len() - 1], "DROP", "nothing forwarded: {last:?}");
    assert!(
        !chain
            .iter()
            .any(|r| r.last().is_some_and(|a| a == "ACCEPT") && r[0] == "-i")
    );
    let has = |table: &str, chain: &str, want: &[&str]| {
        extra.iter().any(|(t, c, r)| {
            *t == table && *c == chain && want.iter().all(|w| r.contains(&w.to_string()))
        })
    };
    assert!(has("nat", "PREROUTING", &["tcp", "REDIRECT", "7455"]));
    assert!(has("nat", "PREROUTING", &["udp", "53", "REDIRECT", "7453"]));
    assert!(has("filter", "INPUT", &["tcp", "7455", "ACCEPT"]));
    assert!(has("filter", "INPUT", &["udp", "7453", "ACCEPT"]));
    // The accepts are put in after the drop, each first: they come before it.
    let drop_at = extra
        .iter()
        .position(|(_, c, r)| *c == "INPUT" && r.contains(&"DROP".to_string()))
        .unwrap();
    let accept_at = extra
        .iter()
        .position(|(_, c, r)| *c == "INPUT" && r.contains(&"ACCEPT".to_string()))
        .unwrap();
    assert!(accept_at > drop_at);
    let (open, open_extra) = crate::gvisor::firewall_rules(false);
    assert_eq!(open.last().unwrap().last().unwrap(), "ACCEPT");
    assert!(
        !open_extra
            .iter()
            .any(|(_, _, r)| r.contains(&"REDIRECT".to_string()))
    );
}

#[test]
fn a_redirected_connection_to_a_private_range_is_refused() {
    for ip in [
        "10.1.2.3",
        "192.168.1.1",
        "127.0.0.1",
        "169.254.169.254",
        "198.18.0.1",
        "::1",
    ] {
        assert!(refused_for_gvisor(ip.parse().unwrap()), "{ip}");
    }
    for ip in ["1.1.1.1", "140.82.112.3"] {
        assert!(!refused_for_gvisor(ip.parse().unwrap()), "{ip}");
    }
}

/// With an allowlist the proxy keeps to the names, as msb cannot once DNS
/// goes through the proxy: a name off the list gets no DNS answer, a
/// connection naming it (SNI) gets nothing through, and both are logged as
/// refused; a listed name works.
#[tokio::test]
async fn an_allowlist_is_kept_by_the_proxy_and_its_refusals_logged() {
    let s = Setup::new(vec![fake_resolver().await]);
    {
        let mut e = s.entry.clone();
        e.allow = Some(vec!["api.example.com".into()]);
        e.deny = vec!["bad.example.com".into()];
        s.egress.apply(&Registry { sandboxes: vec![e] });
    }
    let off = dns::parse(&ask_relay(&s, &dns::tests::query(1, "leak.attacker.example", 1)).await)
        .unwrap();
    assert_eq!(off.rcode, "NXDOMAIN");
    let on = dns::parse(&ask_relay(&s, &dns::tests::query(2, "api.example.com", 1)).await).unwrap();
    assert_eq!(on.rcode, "NOERROR");
    let echo = echo_tcp().await;
    // To a listed name: through.
    let (_, mut c) = socks_connect(s.socks(), echo).await;
    let hello = peek::tests::client_hello("api.example.com");
    c.write_all(&hello).await.unwrap();
    let mut back = vec![0u8; hello.len()];
    c.read_exact(&mut back).await.unwrap();
    drop(c);
    // To a name off the list: nothing comes back, the connection ends.
    let (_, mut c) = socks_connect(s.socks(), echo).await;
    c.write_all(&peek::tests::client_hello("other.example.org"))
        .await
        .unwrap();
    let mut b = [0u8; 16];
    let n = tokio::time::timeout(Duration::from_secs(5), c.read(&mut b))
        .await
        .unwrap()
        .unwrap_or(0);
    assert_eq!(n, 0, "nothing echoed for a name off the list");
    let recs = until(|| {
        let r = s.records();
        (r.iter().filter(|r| r.is_blocked()).count() >= 2).then_some(r)
    })
    .await;
    let refused: Vec<String> = recs
        .iter()
        .filter_map(|r| match &r.ev {
            Event::Blocked { host, by, .. } if by == "egress" => host.clone(),
            _ => None,
        })
        .collect();
    assert!(
        refused.contains(&"leak.attacker.example".to_string()),
        "{refused:?}"
    );
    assert!(
        refused.contains(&"other.example.org".to_string()),
        "{refused:?}"
    );
    assert!(!refused.contains(&"api.example.com".to_string()));
    let mut e = s.entry.clone();
    e.deny = vec!["bad.example.com".into()];
    assert!(
        e.refuses(Some("x.bad.example.com")).is_some(),
        "a denied name's subdomains too"
    );
    assert!(e.refuses(Some("good.example.com")).is_none());
    assert!(
        e.refuses(None).is_none(),
        "no allowlist: an address alone is fine"
    );
}

#[test]
fn the_socket_table_names_whose_socket_it_is() {
    let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:1F90 054D7F7F:1D1E 01 00000000:00000000 00:00000000 00000000  1001        0 12345 1\n   1: 0100007F:2000 00000000:0000 07 00000000:00000000 00:00000000 00000000  0        0 1 1\n";
    let local: SocketAddr = "127.0.0.1:8080".parse().unwrap();
    let remote: SocketAddr = "127.127.77.5:7454".parse().unwrap();
    assert_eq!(owner_of_socket(table, local, Some(remote)), Some(1001));
    assert_eq!(
        owner_of_socket(table, local, None),
        None,
        "connected: not the unconnected one"
    );
    assert_eq!(
        owner_of_socket(table, "127.0.0.1:8192".parse().unwrap(), None),
        Some(0)
    );
    assert_eq!(
        owner_of_socket(table, "127.0.0.1:9".parse().unwrap(), None),
        None
    );
}

#[tokio::test]
async fn a_connection_of_this_user_is_its_own() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    let c = TcpStream::connect(a).await.unwrap();
    let (s, _) = l.accept().await.unwrap();
    assert!(same_user(&s));
    drop(c);
}

/// ISO-3: an allowlisted name opens only the addresses the sandbox's own
/// DNS got for it. A connection to another address saying (SNI) it is for
/// a listed name gets nothing through; the same name at the address DNS
/// answered for it works.
#[tokio::test]
async fn an_allowlisted_name_does_not_open_another_address() {
    let s = Setup::new(vec![fake_resolver().await]);
    {
        let mut e = s.entry.clone();
        e.allow = Some(vec!["api.example.com".into()]);
        s.egress.apply(&Registry { sandboxes: vec![e] });
    }
    // The attacker's server: an address no DNS answer gave.
    let other = {
        let l = TcpListener::bind("127.0.0.2:0").await.unwrap();
        let a = l.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut c, _) = l.accept().await.unwrap();
                tokio::spawn(async move {
                    let (mut r, mut w) = c.split();
                    let _ = tokio::io::copy(&mut r, &mut w).await;
                });
            }
        });
        a
    };
    let hello = peek::tests::client_hello("api.example.com");
    let nothing_back = |mut c: TcpStream, hello: Vec<u8>| async move {
        c.write_all(&hello).await.unwrap();
        let mut b = [0u8; 16];
        tokio::time::timeout(Duration::from_secs(5), c.read(&mut b))
            .await
            .unwrap()
            .unwrap_or(0)
    };
    // Before any lookup, even the listed name's address is closed.
    let echo = echo_tcp().await;
    let (_, c) = socks_connect(s.socks(), echo).await;
    assert_eq!(nothing_back(c, hello.clone()).await, 0, "no lookup yet");
    // The fake resolver answers 127.0.0.1 for every name.
    let on = dns::parse(&ask_relay(&s, &dns::tests::query(2, "api.example.com", 1)).await).unwrap();
    assert_eq!(on.rcode, "NOERROR");
    let (_, c) = socks_connect(s.socks(), other).await;
    assert_eq!(nothing_back(c, hello.clone()).await, 0, "another address");
    // A plain HTTP Host header is held to the same.
    let (_, c) = socks_connect(s.socks(), other).await;
    let get = b"GET / HTTP/1.1\r\nHost: api.example.com\r\n\r\n".to_vec();
    assert_eq!(nothing_back(c, get).await, 0, "Host to another address");
    // The address DNS answered: through.
    let (_, mut c) = socks_connect(s.socks(), echo).await;
    c.write_all(&hello).await.unwrap();
    let mut back = vec![0u8; hello.len()];
    c.read_exact(&mut back).await.unwrap();
    assert_eq!(back, hello);
}

/// ISO-4 and ISO-5: a gVisor sandbox's redirected connection never goes to
/// the machine's own addresses (the proxy would dial the host itself) or
/// a cloud host service (Azure's WireServer is a public address), and the
/// firewall drops both before anything is redirected.
#[test]
fn a_redirected_connection_to_the_hosts_own_address_is_refused() {
    let own = crate::addrs::own();
    assert!(!own.is_empty(), "this machine has an address");
    for c in own.iter().filter(|c| c.addr.is_ipv4()) {
        assert!(refused_for_gvisor(c.addr), "{c:?}");
    }
    assert!(refused_for_gvisor("168.63.129.16".parse().unwrap()));
    assert!(refused_for_gvisor("100.100.100.200".parse().unwrap()));
    for audit in [false, true] {
        let (chain, extra) = crate::gvisor::firewall_rules(audit);
        assert!(
            chain
                .iter()
                .any(|r| r.contains(&"168.63.129.16/32".to_string())
                    && r.last().is_some_and(|x| x == "DROP")),
            "{chain:?}"
        );
        if audit {
            // Nothing for the host's own addresses is redirected to the
            // proxy: it stays in INPUT, where the sandbox links are dropped.
            let ret = extra
                .iter()
                .position(|(t, c, r)| {
                    *t == "nat"
                        && *c == "PREROUTING"
                        && r.contains(&"LOCAL".to_string())
                        && r.last().is_some_and(|x| x == "RETURN")
                })
                .unwrap_or_else(|| panic!("{extra:?}"));
            let tcp = extra
                .iter()
                .position(|(t, c, r)| {
                    *t == "nat"
                        && *c == "PREROUTING"
                        && r.contains(&"REDIRECT".to_string())
                        && !r.contains(&"--dport".to_string())
                })
                .unwrap();
            // Inserted later = comes first in the chain.
            assert!(ret > tcp, "{extra:?}");
        }
    }
}
