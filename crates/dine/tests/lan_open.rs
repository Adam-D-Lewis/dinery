use dine::lan_open::Origins;

#[test]
fn the_app_urls_origin_is_allowed() {
    let o = Origins::new("https://dine.example.net/", None);
    assert!(o.allows(Some("https://dine.example.net")));
    let o = Origins::new("https://dine.example.net:443/app/", None);
    assert!(o.allows(Some("https://dine.example.net")), "default port");
}

#[test]
fn any_other_origin_is_refused() {
    let o = Origins::new("https://dine.example.net/", None);
    for bad in [
        "https://evil.example.com",
        "http://dine.example.net",
        "https://dine.example.net:8443",
        "https://dine.example.net.evil.example.com",
        "https://dine.example.net/",
        "null",
        "",
    ] {
        assert!(!o.allows(Some(bad)), "{bad}");
    }
}

#[test]
fn a_request_without_an_origin_is_refused() {
    let o = Origins::new("https://dine.example.net/", Some("*"));
    assert!(!o.allows(None));
}

#[test]
fn extra_origins_come_from_a_comma_separated_list_and_star_is_not_a_wildcard() {
    let o = Origins::new(
        "https://dine.example.net/",
        Some("http://127.0.0.1:8080, http://localhost:5173,,*"),
    );
    assert!(o.allows(Some("http://127.0.0.1:8080")));
    assert!(o.allows(Some("http://localhost:5173")));
    assert!(o.allows(Some("https://dine.example.net")));
    assert!(!o.allows(Some("https://evil.example.com")));
    assert!(!o.allows(Some("*")));
}

/// The bridge between one WebSocket and its request stream, over an
/// in-memory connection with tokio-websockets' client as the browser.
mod closing {
    use dine::lan_open::bridge;
    use futures_core::Stream;
    use futures_sink::Sink;
    use std::future::poll_fn;
    use std::pin::Pin;
    use std::time::Duration;
    use tokio::io::{AsyncWriteExt, DuplexStream};
    use tokio::task::JoinHandle;
    use tokio_websockets::{ClientBuilder, Message, ServerBuilder, WebSocketStream};

    /// The browser's end of the WebSocket, the far end of the request
    /// stream (where dined answers), and the bridge.
    fn bridged() -> (
        WebSocketStream<DuplexStream>,
        DuplexStream,
        JoinHandle<anyhow::Result<()>>,
    ) {
        let (server, browser) = tokio::io::duplex(64 * 1024);
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        let task = tokio::spawn(bridge(ServerBuilder::new().serve(server), ours));
        (ClientBuilder::new().take_over(browser), theirs, task)
    }

    async fn next(
        ws: &mut WebSocketStream<DuplexStream>,
    ) -> Option<Result<Message, tokio_websockets::Error>> {
        tokio::time::timeout(
            Duration::from_secs(10),
            poll_fn(|cx| Pin::new(&mut *ws).poll_next(cx)),
        )
        .await
        .expect("the bridge went silent")
    }

    async fn ends(task: JoinHandle<anyhow::Result<()>>) {
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("the bridge did not end")
            .unwrap()
            .unwrap();
    }

    /// A browser answers dined's ping and its Close, as Chromium does. Were
    /// the connection dropped before those answers are read, the kernel
    /// would reset it, and a browser that gets the reset loses the reply it
    /// has not read yet.
    #[tokio::test]
    async fn a_reply_ends_with_a_close_handshake_the_browser_can_answer() {
        let (mut ws, mut stream, task) = bridged();
        stream.write_all(b"reply").await.unwrap();
        drop(stream);
        let mut got = Vec::new();
        while let Some(m) = next(&mut ws).await {
            let m = m.expect("dined dropped the connection before the browser answered");
            if m.is_binary() {
                got.extend_from_slice(&m.into_payload());
            }
        }
        assert_eq!(got, b"reply");
        ends(task).await;
    }

    /// A browser that never answers the Close does not hold its connection
    /// slot for long.
    #[tokio::test]
    async fn a_browser_that_never_answers_the_close_is_dropped_soon() {
        let (_ws, stream, task) = bridged();
        drop(stream);
        ends(task).await;
    }

    /// dined answers a browser that closes first, and ends.
    #[tokio::test]
    async fn the_browser_may_close_first() {
        let (mut ws, _stream, task) = bridged();
        poll_fn(|cx| Pin::new(&mut ws).poll_close(cx))
            .await
            .unwrap();
        ends(task).await;
    }
}

mod over_a_real_websocket {
    use dine_proto::frame::{FrameDecoder, encode};
    use dine_proto::{Event, Request, Response};
    use futures_core::Stream;
    use futures_sink::Sink;
    use std::future::poll_fn;
    use std::pin::Pin;
    use std::process::{Child, Command};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio_websockets::{ClientBuilder, Message, WebSocketStream};

    const ORIGIN: &str = "http://127.0.0.1:8080";
    /// What the sign-in proxy in front of the port proves itself with.
    const SECRET: &str = "lan-proxy-secret-for-this-test-0123456789";

    struct Dined(
        Child,
        std::path::PathBuf,
        // The LAN-open port, held until this dined is gone.
        #[allow(dead_code)] std::sync::MutexGuard<'static, ()>,
    );

    impl Drop for Dined {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    /// A dined with no workspaces needs no microsandbox. Its identity and
    /// fleet are written first, so it never waits for a relay.
    fn start() -> (Dined, iroh::PublicKey) {
        let port = crate::common::lan_port();
        let home = std::env::temp_dir().join(format!("dine-lan-open-{}", std::process::id()));
        let data = home.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let key = iroh::SecretKey::generate();
        let hex: String = key.to_bytes().iter().map(|b| format!("{b:02x}")).collect();
        std::fs::write(data.join("identity"), hex).unwrap();
        let fleet = dine::fleet::Fleet::genesis(&key, "m", "https://relay.example.net", 1);
        std::fs::write(data.join("fleet.json"), serde_json::to_vec(&fleet).unwrap()).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_dine"))
            .args(["daemon", "--lan-open"])
            .env("DINE_HOME", &home)
            .env("DINE_GUEST", home.join("no-guest"))
            .env("DINE_LAN_ORIGINS", ORIGIN)
            .env("DINE_LAN_PROXY_SECRET", SECRET)
            // Once a way to take connections without the secret.
            .env("DINE_LAN_TRUST_NETWORK", "1")
            .env("DINE_RELAY", "https://relay.example.net")
            .spawn()
            .unwrap();
        (Dined(child, home, port), key.public())
    }

    async fn handshake(origin: Option<&str>) -> (TcpStream, String) {
        handshake_with(origin, Some(SECRET)).await
    }

    /// The handshake, with the proxy's secret (`X-Dine-Proxy-Secret`) or none.
    async fn handshake_with(origin: Option<&str>, secret: Option<&str>) -> (TcpStream, String) {
        let mut tcp = loop {
            match TcpStream::connect(("127.0.0.1", dine::lan_open::PORT)).await {
                Ok(c) => break c,
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        };
        let origin = origin
            .map(|o| format!("Origin: {o}\r\n"))
            .unwrap_or_default();
        let secret = secret
            .map(|s| format!("X-Dine-Proxy-Secret: {s}\r\n"))
            .unwrap_or_default();
        let req = format!(
            "GET /ws HTTP/1.1\r\nHost: dine\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n{origin}{secret}\r\n"
        );
        tcp.write_all(req.as_bytes()).await.unwrap();
        let mut head = Vec::new();
        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
            let mut b = [0u8; 1];
            if tcp.read(&mut b).await.unwrap() == 0 {
                break;
            }
            head.push(b[0]);
        }
        (tcp, String::from_utf8(head).unwrap())
    }

    async fn open() -> WebSocketStream<TcpStream> {
        let (tcp, head) = handshake(Some(ORIGIN)).await;
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        ClientBuilder::new().take_over(tcp)
    }

    async fn send(ws: &mut WebSocketStream<TcpStream>, bytes: Vec<u8>) {
        poll_fn(|cx| Pin::new(&mut *ws).poll_ready(cx))
            .await
            .unwrap();
        Pin::new(&mut *ws)
            .start_send(Message::binary(bytes))
            .unwrap();
        poll_fn(|cx| Pin::new(&mut *ws).poll_flush(cx))
            .await
            .unwrap();
    }

    async fn next<T: serde::de::DeserializeOwned>(
        ws: &mut WebSocketStream<TcpStream>,
        dec: &mut FrameDecoder,
    ) -> T {
        loop {
            if let Some(f) = dec.next_frame().unwrap() {
                return f;
            }
            let m = tokio::time::timeout(
                Duration::from_secs(10),
                poll_fn(|cx| Pin::new(&mut *ws).poll_next(cx)),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap();
            // dined pings to keep quiet sockets alive (first tick is immediate);
            // control frames are not part of the protocol under test.
            if m.is_ping() || m.is_pong() {
                continue;
            }
            assert!(m.is_binary(), "{m:?}");
            dec.push(&m.into_payload());
        }
    }

    async fn request(r: &Request) -> Response {
        let mut ws = open().await;
        send(&mut ws, encode(r)).await;
        next(&mut ws, &mut FrameDecoder::default()).await
    }

    #[tokio::test]
    async fn list_watch_and_the_origin_rule() {
        let (_dined, machine) = start();

        // Only the sign-in proxy gets in: from the first connection, one
        // without its secret, or with a wrong one, is refused. There is no
        // time it is taken on trust, whatever the environment says.
        for secret in [None, Some("a-guess"), Some(&SECRET[..SECRET.len() - 1])] {
            let (_, head) = handshake_with(Some(ORIGIN), secret).await;
            assert!(head.starts_with("HTTP/1.1 403"), "{secret:?}: {head}");
        }

        let list = request(&Request::List).await;
        assert!(
            matches!(&list, Response::Workspaces { workspaces, .. } if workspaces.is_empty()),
            "{list:?}"
        );

        let mut ws = open().await;
        let mut dec = FrameDecoder::default();
        send(&mut ws, encode(&Request::Watch { usage: false })).await;
        let ok: Response = next(&mut ws, &mut dec).await;
        assert!(matches!(ok, Response::Ok), "{ok:?}");
        let ev: Event = next(&mut ws, &mut dec).await;
        assert!(matches!(ev, Event::Workspaces { .. }), "{ev:?}");

        let fleet = request(&Request::Fleet).await;
        assert!(
            matches!(&fleet, Response::Fleet { machines, .. } if machines[0].id == machine.to_string()),
            "the answering machine comes first: {fleet:?}"
        );

        let add = request(&Request::AddClient {
            key: machine.to_string(),
            name: "laptop".into(),
        })
        .await;
        assert!(
            matches!(&add, Response::Error { message } if message == "not allowed"),
            "{add:?}"
        );
        let revoke = request(&Request::Revoke {
            id: machine.to_string(),
        })
        .await;
        assert!(
            matches!(&revoke, Response::Error { message } if message.contains("only the owner")),
            "{revoke:?}"
        );

        for origin in [Some("https://evil.example.com"), None] {
            let (_, head) = handshake(origin).await;
            assert!(head.starts_with("HTTP/1.1 403"), "{origin:?}: {head}");
        }
        // The proxy has proven itself (the requests above): from now on,
        // and after a restart, anyone else is not the sign-in proxy: refused.
        for secret in [None, Some("a-guess"), Some(&SECRET[..SECRET.len() - 1])] {
            let (_, head) = handshake_with(Some(ORIGIN), secret).await;
            assert!(head.starts_with("HTTP/1.1 403"), "{secret:?}: {head}");
        }
    }
}
