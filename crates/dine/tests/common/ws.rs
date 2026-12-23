//! The web app's terminal over dined's LAN-open WebSocket: one WebSocket
//! per stream, its binary messages the stream's bytes (`web/src/ws-transport.ts`).

use dine_proto::frame::{FrameDecoder, encode};
use dine_proto::term::{TermDecoder, TermFrame};
use dine_proto::{AgentId, AttachHello, Request, Response};
use futures_core::Stream;
use futures_sink::Sink;
use std::future::poll_fn;
use std::net::SocketAddr;
use std::pin::Pin;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_websockets::{ClientBuilder, Message, WebSocketStream};

pub const ORIGIN: &str = "http://127.0.0.1:8080";

type Ws = WebSocketStream<TcpStream>;

/// Opens a WebSocket to dined, as a browser does: one try, no retries.
pub async fn open(addr: SocketAddr) -> std::io::Result<Ws> {
    open_as(addr, None).await
}

/// As `open`, with the email the sign-in proxy names the person by.
async fn open_as(addr: SocketAddr, email: Option<&str>) -> std::io::Result<Ws> {
    open_on(addr, email, None).await
}

/// As `open_as`, to the machine `machine` through the LAN gateway.
async fn open_on(
    addr: SocketAddr,
    email: Option<&str>,
    machine: Option<&str>,
) -> std::io::Result<Ws> {
    let path = machine.map_or_else(|| "/ws".to_owned(), |m| format!("/ws?machine={m}"));
    let mut tcp = TcpStream::connect(addr).await?;
    let who = email.map_or_else(String::new, |e| format!("X-Auth-Request-Email: {e}\r\n"))
        + &format!("X-Dine-Proxy-Secret: {}\r\n", super::LAN_PROXY_SECRET);
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: dine\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: {ORIGIN}\r\n{who}\r\n"
    );
    tcp.write_all(req.as_bytes()).await?;
    let mut head = Vec::new();
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let mut b = [0u8; 1];
        if tcp.read(&mut b).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        head.push(b[0]);
    }
    let head = String::from_utf8_lossy(&head);
    if !head.starts_with("HTTP/1.1 101") {
        return Err(std::io::Error::other(head.into_owned()));
    }
    Ok(ClientBuilder::new().take_over(tcp))
}

async fn send(ws: &mut Ws, bytes: Vec<u8>) {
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

/// The next binary message, or None once the WebSocket has ended.
async fn recv(ws: &mut Ws) -> Option<Vec<u8>> {
    loop {
        match poll_fn(|cx| Pin::new(&mut *ws).poll_next(cx)).await {
            Some(Ok(m)) if m.is_binary() => return Some(m.into_payload().to_vec()),
            Some(Ok(m)) if m.is_close() => return None,
            Some(Ok(_)) => continue,
            _ => return None,
        }
    }
}

/// One request from the web app of the person the sign-in proxy names
/// `email`, and its reply.
pub async fn request_as(addr: SocketAddr, email: &str, r: Request) -> Response {
    request_with(addr, Some(email), r).await
}

/// As `request_as`, with the proxy naming nobody when `email` is None.
pub async fn request_with(addr: SocketAddr, email: Option<&str>, r: Request) -> Response {
    request_on(addr, email, None, r).await
}

/// As `request_with`, answered by `machine` through the LAN gateway.
pub async fn request_on(
    addr: SocketAddr,
    email: Option<&str>,
    machine: Option<&str>,
    r: Request,
) -> Response {
    let mut ws = open_on(addr, email, machine).await.unwrap();
    send(&mut ws, encode(&r)).await;
    let mut dec = FrameDecoder::default();
    loop {
        if let Some(r) = dec.next_frame().unwrap() {
            return r;
        }
        let b = recv(&mut ws).await.expect("closed before the reply");
        dec.push(&b);
    }
}

/// As `request_with`, but None when dined does not take the connection or
/// answer within 5 s (while it restarts) instead of failing.
#[allow(dead_code)]
pub async fn request_with_timeout(
    addr: SocketAddr,
    email: Option<&str>,
    r: Request,
) -> Option<Response> {
    let ask = async {
        let mut ws = open_on(addr, email, None).await.ok()?;
        send(&mut ws, encode(&r)).await;
        let mut dec = FrameDecoder::default();
        loop {
            if let Some(r) = dec.next_frame().ok()? {
                return Some(r);
            }
            dec.push(&recv(&mut ws).await?);
        }
    };
    tokio::time::timeout(Duration::from_secs(5), ask)
        .await
        .ok()
        .flatten()
}

/// An attached web terminal, and the text it has shown.
pub struct WebTerm {
    ws: Ws,
    term: TermDecoder,
    pub screen: String,
}

impl WebTerm {
    pub async fn attach(addr: SocketAddr, agent: &AgentId) -> std::io::Result<WebTerm> {
        WebTerm::attach_as(addr, None, agent).await
    }

    /// As `attach`, as the person the proxy names `email`.
    pub async fn attach_as(
        addr: SocketAddr,
        email: Option<&str>,
        agent: &AgentId,
    ) -> std::io::Result<WebTerm> {
        let mut ws = open_as(addr, email).await?;
        send(
            &mut ws,
            encode(&Request::Attach {
                agent: agent.clone(),
            }),
        )
        .await;
        let mut dec = FrameDecoder::default();
        let reply: Response = loop {
            if let Some(r) = dec.next_frame().unwrap() {
                break r;
            }
            let Some(b) = recv(&mut ws).await else {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            };
            dec.push(&b);
        };
        if !matches!(reply, Response::Ok) {
            return Err(std::io::Error::other(format!("{reply:?}")));
        }
        let mut term = TermDecoder::default();
        term.push(&dec.into_remainder());
        let hello = TermFrame::Hello(AttachHello {
            interactive: true,
            cols: 100,
            rows: 30,
            activity: false,
            proofs: false,
            from: None,
        });
        send(&mut ws, hello.encode()).await;
        Ok(WebTerm {
            ws,
            term,
            screen: String::new(),
        })
    }

    /// Reads until the screen shows `needle`; false if the stream ends first.
    pub async fn until(&mut self, needle: &str, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while !self.screen.contains(needle) {
            while let Some(f) = self.term.next_frame().unwrap() {
                if let TermFrame::Data(d) = f {
                    self.screen.push_str(&String::from_utf8_lossy(&d));
                }
            }
            if self.screen.contains(needle) {
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(left, recv(&mut self.ws)).await {
                Ok(Some(b)) => self.term.push(&b),
                Ok(None) => return false,
                Err(_) => panic!("never saw {needle:?}; screen: {:?}", self.screen),
            }
        }
        true
    }

    /// Waits for the stream to end, as it does when dined stops.
    pub async fn ended(&mut self, within: Duration) {
        tokio::time::timeout(within, async {
            while recv(&mut self.ws).await.is_some() {}
        })
        .await
        .expect("the terminal's stream did not end");
    }
}

/// The web app's `Watch` stream, as the person the proxy names `email`.
pub struct WebWatch {
    ws: Ws,
    dec: FrameDecoder,
}

impl WebWatch {
    pub async fn open(addr: SocketAddr, email: &str, usage: bool) -> WebWatch {
        WebWatch::open_on(addr, email, None, usage).await
    }

    /// As `open`, watching `machine` through the LAN gateway.
    pub async fn open_on(
        addr: SocketAddr,
        email: &str,
        machine: Option<&str>,
        usage: bool,
    ) -> WebWatch {
        let mut ws = open_on(addr, Some(email), machine).await.unwrap();
        send(&mut ws, encode(&Request::Watch { usage })).await;
        let mut w = WebWatch {
            ws,
            dec: FrameDecoder::default(),
        };
        let r: Response = w.frame(Duration::from_secs(10)).await.expect("no reply");
        assert!(matches!(r, Response::Ok), "{r:?}");
        w
    }

    async fn frame<T: serde::de::DeserializeOwned>(&mut self, within: Duration) -> Option<T> {
        let deadline = Instant::now() + within;
        loop {
            if let Some(f) = self.dec.next_frame().unwrap() {
                return Some(f);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(left, recv(&mut self.ws)).await {
                Ok(Some(b)) => self.dec.push(&b),
                _ => return None,
            }
        }
    }

    /// The next event, as its JSON, or None if none comes `within`.
    pub async fn next(&mut self, within: Duration) -> Option<serde_json::Value> {
        self.frame(within).await
    }
}

impl WebWatch {
    /// Whether the stream ends `within`, whatever it sends until then.
    pub async fn ended(&mut self, within: Duration) -> bool {
        tokio::time::timeout(within, async {
            while recv(&mut self.ws).await.is_some() {}
        })
        .await
        .is_ok()
    }
}

/// A plain HTTP GET of `target` through the sign-in proxy's port, as a
/// browser's `<img>` sends it, as the person the proxy names `email`, with
/// `extra` headers. Its status, header lines (lowercase) and body.
pub async fn get_as(
    addr: SocketAddr,
    email: Option<&str>,
    target: &str,
    extra: &[(&str, &str)],
) -> (u16, String, Vec<u8>) {
    let mut tcp = TcpStream::connect(addr).await.unwrap();
    let mut head = format!("GET {target} HTTP/1.1\r\nHost: dine\r\n");
    if let Some(e) = email {
        head += &format!("X-Auth-Request-Email: {e}\r\n");
    }
    head += &format!("X-Dine-Proxy-Secret: {}\r\n", super::LAN_PROXY_SECRET);
    for (k, v) in extra {
        head += &format!("{k}: {v}\r\n");
    }
    head += "\r\n";
    tcp.write_all(head.as_bytes()).await.unwrap();
    let mut all = Vec::new();
    tcp.read_to_end(&mut all).await.unwrap();
    let end = all
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a whole head");
    let head = String::from_utf8_lossy(&all[..end]).to_ascii_lowercase();
    let code = head[9..12].parse().unwrap();
    (code, head, all[end + 4..].to_vec())
}
