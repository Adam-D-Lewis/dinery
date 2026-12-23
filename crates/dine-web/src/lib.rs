//! The iroh client for the web app, compiled to wasm. Browsers have no UDP,
//! so every connection goes through the machine's relay. JSON crosses the
//! JavaScript boundary as strings, so the TypeScript side owns no protocol
//! logic beyond the shapes in dine-proto.

use dine_proto::frame::FrameDecoder;
use dine_proto::term::{TermDecoder, TermFrame};
use dine_proto::{AttachHello, Event, MachineInfo, Request, Response};
use iroh::endpoint::{Connection, RecvStream, SendStream, presets};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey};
use std::cell::RefCell;
use std::collections::HashMap;
use tokio::sync::Mutex;
use wasm_bindgen::prelude::*;

const CLIENT_ALPN: &[u8] = b"dine/client/1";
const PREVIEW_ALPN: &[u8] = b"dine/preview/1";
/// Asking to join the fleet, before this device is in it (docs/pairing.md).
const PAIR_ALPN: &[u8] = b"dine/pair/1";

fn err(e: impl std::fmt::Display) -> JsError {
    JsError::new(&e.to_string())
}

#[wasm_bindgen]
pub struct Node {
    secret: SecretKey,
    endpoints: RefCell<HashMap<String, Endpoint>>,
    conns: RefCell<HashMap<String, Connection>>,
    previews: RefCell<HashMap<String, Connection>>,
    pairs: RefCell<HashMap<String, Connection>>,
}

#[wasm_bindgen]
impl Node {
    /// Restores a node from its hex secret, or makes a new identity.
    #[wasm_bindgen(constructor)]
    pub fn new(secret_hex: Option<String>) -> Result<Node, JsError> {
        let secret = match secret_hex {
            Some(h) => h.parse().map_err(err)?,
            None => SecretKey::generate(),
        };
        Ok(Node {
            secret,
            endpoints: RefCell::default(),
            conns: RefCell::default(),
            previews: RefCell::default(),
            pairs: RefCell::default(),
        })
    }

    pub fn secret(&self) -> String {
        self.secret
            .to_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    pub fn id(&self) -> String {
        self.secret.public().to_string()
    }

    /// Sends one request to a machine. Both sides are JSON strings.
    pub async fn request(&self, machine: String, req: String) -> Result<String, JsError> {
        let (machine, v) = self.signed(&machine, &req)?;
        let conn = self.client_conn(&machine).await?;
        let resp = request(&conn, &v)
            .await
            .inspect_err(|_| self.forget(&machine))?;
        serde_json::to_string(&resp).map_err(err)
    }

    /// One request on the pair ALPN, as a device not in the fleet yet:
    /// `pair_start`, `pair_poll` or `pair_redeem` (docs/pairing.md).
    pub async fn pair(&self, machine: String, req: String) -> Result<String, JsError> {
        let machine: MachineInfo = serde_json::from_str(&machine).map_err(err)?;
        let req: serde_json::Value = serde_json::from_str(&req).map_err(err)?;
        let cached = self.pairs.borrow().get(&machine.id).cloned();
        let conn = match cached.filter(|c| c.close_reason().is_none()) {
            Some(c) => c,
            None => {
                let c = self.dial(&machine, PAIR_ALPN).await?;
                self.pairs
                    .borrow_mut()
                    .insert(machine.id.clone(), c.clone());
                c
            }
        };
        let resp = request(&conn, &req).await.inspect_err(|_| {
            self.pairs.borrow_mut().remove(&machine.id);
        })?;
        serde_json::to_string(&resp).map_err(err)
    }

    /// Sends one request whose answer comes in several frames (`Propose`
    /// with `stream`), signed as `request` signs. `Replies.next()` gives
    /// each frame; the request side stays open until the last, since the
    /// machine takes its end as the app hanging up.
    pub async fn request_stream(&self, machine: String, req: String) -> Result<Replies, JsError> {
        let (machine, v) = self.signed(&machine, &req)?;
        let conn = self.client_conn(&machine).await?;
        let opened = async {
            let (mut send, recv) = conn.open_bi().await.map_err(err)?;
            send.write_all(&dine_proto::frame::encode(&v))
                .await
                .map_err(err)?;
            Ok::<_, JsError>((send, recv))
        };
        let (send, recv) = opened.await.inspect_err(|_| self.forget(&machine))?;
        Ok(Replies {
            recv: Mutex::new((recv, FrameDecoder::default())),
            send: std::sync::Mutex::new(Some(send)),
            closed: tokio::sync::watch::channel(false).0,
            done: std::cell::Cell::new(false),
        })
    }

    pub async fn watch(&self, machine: String) -> Result<Watch, JsError> {
        let machine: MachineInfo = serde_json::from_str(&machine).map_err(err)?;
        let conn = self.client_conn(&machine).await?;
        let (mut send, recv) = conn.open_bi().await.map_err(err)?;
        send.write_all(&dine_proto::frame::encode(&Request::Watch { usage: true }))
            .await
            .map_err(err)?;
        let w = Watch {
            recv: Mutex::new((recv, FrameDecoder::default())),
            _send: send,
        };
        match w.next_frame::<Response>().await? {
            Some(Response::Ok) => Ok(w),
            Some(Response::Error { message }) => Err(JsError::new(&message)),
            other => Err(err(format!("unexpected reply {other:?}"))),
        }
    }

    pub async fn attach(
        &self,
        machine: String,
        agent: String,
        cols: u16,
        rows: u16,
        run: f64,
        bytes: f64,
    ) -> Result<Term, JsError> {
        let from = Some(dine_proto::At {
            run: run as u64,
            bytes: bytes as u64,
        });
        let machine: MachineInfo = serde_json::from_str(&machine).map_err(err)?;
        let agent = agent.parse().map_err(err)?;
        let conn = self.client_conn(&machine).await?;
        let (mut send, recv, early) = open_switching(&conn, &Request::Attach { agent }).await?;
        let mut term_dec = TermDecoder::default();
        term_dec.push(&early);
        send.write_all(
            &TermFrame::Hello(AttachHello {
                interactive: true,
                cols,
                rows,
                activity: false,
                proofs: false,
                from,
            })
            .encode(),
        )
        .await
        .map_err(err)?;
        Ok(Term {
            recv: Mutex::new((recv, term_dec)),
            send: Mutex::new(send),
        })
    }

    /// Opens a raw byte tunnel to a port in a sandbox. Preview origins use
    /// their granted key on the preview ALPN; the app uses its client key.
    pub async fn tunnel(
        &self,
        machine: String,
        workspace: String,
        port: u16,
        preview: bool,
    ) -> Result<Tunnel, JsError> {
        let machine: MachineInfo = serde_json::from_str(&machine).map_err(err)?;
        let workspace = workspace.parse().map_err(err)?;
        let conn = match preview {
            true => self.preview_conn(&machine).await?,
            false => self.client_conn(&machine).await?,
        };
        let opened = async {
            let (send, recv, early) =
                open_switching(&conn, &Request::Tunnel { workspace, port }).await?;
            Ok(Tunnel {
                recv: Mutex::new((recv, early)),
                send: Mutex::new(send),
            })
        };
        opened.await.inspect_err(|_| {
            self.forget(&machine);
            self.previews.borrow_mut().remove(&machine.id);
        })
    }

    /// Opens a voice stream (`Request::VoiceStream`) to the machine that
    /// holds the speech provider's key: raw voice frames both ways;
    /// `dictate`: for dictation (dine::dictation).
    pub async fn voice(&self, machine: String, dictate: bool) -> Result<Tunnel, JsError> {
        let machine: MachineInfo = serde_json::from_str(&machine).map_err(err)?;
        let conn = self.client_conn(&machine).await?;
        let opened = async {
            let (send, recv, early) =
                open_switching(&conn, &Request::VoiceStream { dictate }).await?;
            Ok(Tunnel {
                recv: Mutex::new((recv, early)),
                send: Mutex::new(send),
            })
        };
        opened.await.inspect_err(|_| self.forget(&machine))
    }

    /// Drops cached connections, for example when the page comes back to
    /// the foreground and iOS has silently killed the sockets.
    pub fn reset(&self) {
        self.conns.borrow_mut().clear();
        self.previews.borrow_mut().clear();
        self.pairs.borrow_mut().clear();
    }
}

impl Node {
    /// The machine, and the request as JSON. A request that grants
    /// credentials is signed with this device's key, so the control plane
    /// grants only what this device asked.
    fn signed(
        &self,
        machine: &str,
        req: &str,
    ) -> Result<(MachineInfo, serde_json::Value), JsError> {
        let machine: MachineInfo = serde_json::from_str(machine).map_err(err)?;
        let req: Request = serde_json::from_str(req).map_err(err)?;
        let mut v = serde_json::to_value(&req).map_err(err)?;
        // The fresh key's bytes are only a random nonce.
        let nonce: String = SecretKey::generate().to_bytes()[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        dine_proto::control::sign_request(
            &mut v,
            &machine.id,
            None,
            js_sys_now_ms(),
            nonce,
            self.secret.public().to_string(),
            |m| self.secret.sign(m).to_bytes(),
        );
        Ok((machine, v))
    }

    fn forget(&self, m: &MachineInfo) {
        self.conns.borrow_mut().remove(&m.id);
    }

    async fn client_conn(&self, m: &MachineInfo) -> Result<Connection, JsError> {
        let cached = self.conns.borrow().get(&m.id).cloned();
        if let Some(c) = cached.filter(|c| c.close_reason().is_none()) {
            return Ok(c);
        }
        let c = self.dial(m, CLIENT_ALPN).await?;
        self.conns.borrow_mut().insert(m.id.clone(), c.clone());
        Ok(c)
    }

    async fn preview_conn(&self, m: &MachineInfo) -> Result<Connection, JsError> {
        let cached = self.previews.borrow().get(&m.id).cloned();
        if let Some(c) = cached.filter(|c| c.close_reason().is_none()) {
            return Ok(c);
        }
        let c = self.dial(m, PREVIEW_ALPN).await?;
        self.previews.borrow_mut().insert(m.id.clone(), c.clone());
        Ok(c)
    }

    /// One endpoint per relay: the relay URL a machine uses is the one we dial.
    async fn dial(&self, m: &MachineInfo, alpn: &[u8]) -> Result<Connection, JsError> {
        let id: EndpointId = m.id.parse().map_err(err)?;
        let relay: RelayUrl = m.relay.parse().map_err(err)?;
        let existing = self.endpoints.borrow().get(&m.relay).cloned();
        let ep = match existing {
            Some(ep) => ep,
            None => {
                let ep = bind(self.secret.clone(), relay.clone())
                    .await
                    .map_err(err)?;
                self.endpoints
                    .borrow_mut()
                    .insert(m.relay.clone(), ep.clone());
                ep
            }
        };
        ep.connect(EndpointAddr::new(id).with_relay_url(relay), alpn)
            .await
            .map_err(err)
    }
}

/// The app's endpoint on `relay`, with dinery's post-quantum TLS provider
/// (docs/notes/post-quantum.md), as dined's.
async fn bind(secret: SecretKey, relay: RelayUrl) -> Result<Endpoint, iroh::endpoint::BindError> {
    Endpoint::builder(presets::Empty)
        .crypto_provider(dine_tls::provider())
        .secret_key(secret)
        .relay_mode(RelayMode::custom([relay]))
        .bind()
        .await
}

/// Sends a request that switches the stream to another protocol (attach,
/// tunnel) and waits for the `Ok`. Returns the streams and any bytes that
/// arrived after the reply.
async fn open_switching(
    conn: &Connection,
    req: &Request,
) -> Result<(SendStream, RecvStream, Vec<u8>), JsError> {
    let (mut send, mut recv) = conn.open_bi().await.map_err(err)?;
    send.write_all(&dine_proto::frame::encode(req))
        .await
        .map_err(err)?;
    let mut dec = FrameDecoder::default();
    let resp: Response = loop {
        if let Some(r) = dec.next_frame().map_err(err)? {
            break r;
        }
        let mut buf = vec![0u8; 4096];
        match recv.read(&mut buf).await.map_err(err)? {
            Some(n) => dec.push(&buf[..n]),
            None => return Err(err("closed before reply")),
        }
    };
    match resp {
        Response::Ok => Ok((send, recv, dec.into_remainder())),
        Response::Error { message } => Err(JsError::new(&message)),
        other => Err(err(format!("unexpected reply {other:?}"))),
    }
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = Date, js_name = now)]
    fn date_now() -> f64;
}

/// Now, in Unix milliseconds, from the browser's clock.
#[cfg(target_arch = "wasm32")]
fn js_sys_now_ms() -> u64 {
    date_now() as u64
}

#[cfg(not(target_arch = "wasm32"))]
fn js_sys_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

async fn request<T: serde::Serialize>(conn: &Connection, req: &T) -> Result<Response, JsError> {
    let (mut send, mut recv) = conn.open_bi().await.map_err(err)?;
    send.write_all(&dine_proto::frame::encode(req))
        .await
        .map_err(err)?;
    send.finish().map_err(err)?;
    let bytes = recv
        .read_to_end(dine_proto::frame::MAX_FRAME + 4)
        .await
        .map_err(err)?;
    let mut dec = FrameDecoder::default();
    dec.push(&bytes);
    dec.next_frame()
        .map_err(err)?
        .ok_or_else(|| err("no reply"))
}

#[wasm_bindgen]
pub struct Watch {
    recv: Mutex<(RecvStream, FrameDecoder)>,
    _send: SendStream,
}

#[wasm_bindgen]
impl Watch {
    /// The next event as JSON, or `undefined` when the stream ends.
    pub async fn next(&self) -> Result<Option<String>, JsError> {
        Ok(match self.next_frame::<Event>().await? {
            Some(e) => Some(serde_json::to_string(&e).map_err(err)?),
            None => None,
        })
    }
}

impl Watch {
    async fn next_frame<T: serde::de::DeserializeOwned>(&self) -> Result<Option<T>, JsError> {
        let mut g = self.recv.lock().await;
        let (recv, dec) = &mut *g;
        loop {
            if let Some(f) = dec.next_frame().map_err(err)? {
                return Ok(Some(f));
            }
            let mut buf = vec![0u8; 16 * 1024];
            match recv.read(&mut buf).await.map_err(err)? {
                Some(n) => dec.push(&buf[..n]),
                None => return Ok(None),
            }
        }
    }
}

/// The frames of a `request_stream`.
#[wasm_bindgen]
pub struct Replies {
    recv: Mutex<(RecvStream, FrameDecoder)>,
    /// Apart from `recv`, so `close` never waits for a pending `next`.
    send: std::sync::Mutex<Option<SendStream>>,
    closed: tokio::sync::watch::Sender<bool>,
    /// The last frame (not a `ProposeStep`) was given.
    done: std::cell::Cell<bool>,
}

#[wasm_bindgen]
impl Replies {
    /// The next reply (a `Response`) as JSON, or `undefined` once the last
    /// was given, the machine ended the stream, or `close` was called (a
    /// pending `next` then resolves to `undefined` at once).
    pub async fn next(&self) -> Result<Option<String>, JsError> {
        let mut closed = self.closed.subscribe();
        let mut g = self.recv.lock().await;
        let (recv, dec) = &mut *g;
        loop {
            if self.done.get() || *closed.borrow() {
                return Ok(None);
            }
            if let Some(r) = dec.next_frame::<Response>().map_err(err)? {
                if !matches!(r, Response::ProposeStep { .. }) {
                    self.done.set(true);
                    if let Some(mut s) = self.send.lock().unwrap().take() {
                        let _ = s.finish();
                    }
                }
                return Ok(Some(serde_json::to_string(&r).map_err(err)?));
            }
            let mut buf = vec![0u8; 16 * 1024];
            // Whichever comes first: bytes, or `close`.
            let got = {
                let mut read = std::pin::pin!(recv.read(&mut buf));
                let mut stop = std::pin::pin!(closed.wait_for(|c| *c));
                std::future::poll_fn(|cx| {
                    if stop.as_mut().poll(cx).is_ready() {
                        return std::task::Poll::Ready(None);
                    }
                    read.as_mut().poll(cx).map(Some)
                })
                .await
            };
            match got {
                None => return Ok(None),
                Some(r) => match r.map_err(err)? {
                    Some(n) => dec.push(&buf[..n]),
                    None => return Ok(None),
                },
            }
        }
    }

    /// Abandons the request: the machine stops asking its model, and a
    /// pending `next` resolves to `undefined`. Safe to call at any time,
    /// more than once.
    pub fn close(&self) {
        if let Some(mut s) = self.send.lock().unwrap().take() {
            let _ = s.reset(0u32.into());
        }
        self.closed.send_replace(true);
    }
}

#[wasm_bindgen]
pub struct Term {
    recv: Mutex<(RecvStream, TermDecoder)>,
    send: Mutex<SendStream>,
}

#[wasm_bindgen]
pub struct TermEvent {
    kind: String,
    data: Vec<u8>,
    code: i32,
    status: String,
    cols: u16,
    rows: u16,
    run: f64,
    bytes: f64,
}

#[wasm_bindgen]
impl TermEvent {
    /// `data`, `status`, `exit`, `resize` (the terminal's size, from here
    /// in the output on) or `at` (where the output from here on starts; its
    /// data sets the terminal's modes there).
    #[wasm_bindgen(getter)]
    pub fn kind(&self) -> String {
        self.kind.clone()
    }
    #[wasm_bindgen(getter)]
    pub fn data(&self) -> Vec<u8> {
        self.data.clone()
    }
    #[wasm_bindgen(getter)]
    pub fn code(&self) -> i32 {
        self.code
    }
    /// The status as JSON, for `status` events.
    #[wasm_bindgen(getter)]
    pub fn status(&self) -> String {
        self.status.clone()
    }
    /// The size, for `resize` events.
    #[wasm_bindgen(getter)]
    pub fn cols(&self) -> u16 {
        self.cols
    }
    #[wasm_bindgen(getter)]
    pub fn rows(&self) -> u16 {
        self.rows
    }
    /// The place, for `at` events (`dine_proto::At`).
    #[wasm_bindgen(getter)]
    pub fn run(&self) -> f64 {
        self.run
    }
    #[wasm_bindgen(getter)]
    pub fn bytes(&self) -> f64 {
        self.bytes
    }
}

#[wasm_bindgen]
impl Term {
    /// The next terminal event, or `undefined` when the stream ends.
    pub async fn next(&self) -> Result<Option<TermEvent>, JsError> {
        let mut g = self.recv.lock().await;
        let (recv, dec) = &mut *g;
        loop {
            while let Some(f) = dec.next_frame().map_err(err)? {
                let ev = |kind: &str| TermEvent {
                    kind: kind.into(),
                    data: vec![],
                    code: 0,
                    status: String::new(),
                    cols: 0,
                    rows: 0,
                    run: 0.0,
                    bytes: 0.0,
                };
                match f {
                    TermFrame::Data(data) => return Ok(Some(TermEvent { data, ..ev("data") })),
                    TermFrame::Status(s) => {
                        return Ok(Some(TermEvent {
                            status: serde_json::to_string(&s).map_err(err)?,
                            ..ev("status")
                        }));
                    }
                    TermFrame::Exit(code) => return Ok(Some(TermEvent { code, ..ev("exit") })),
                    TermFrame::Resize { cols, rows } => {
                        return Ok(Some(TermEvent {
                            cols,
                            rows,
                            ..ev("resize")
                        }));
                    }
                    TermFrame::At(s) => {
                        return Ok(Some(TermEvent {
                            data: s.modes.into_bytes(),
                            run: s.at.run as f64,
                            bytes: s.at.bytes as f64,
                            ..ev("at")
                        }));
                    }
                    _ => {}
                }
            }
            let mut buf = vec![0u8; 64 * 1024];
            match recv.read(&mut buf).await.map_err(err)? {
                Some(n) => dec.push(&buf[..n]),
                None => return Ok(None),
            }
        }
    }

    pub async fn write(&self, bytes: Vec<u8>) -> Result<(), JsError> {
        self.send_frame(TermFrame::Data(bytes)).await
    }

    pub async fn resize(&self, cols: u16, rows: u16) -> Result<(), JsError> {
        self.send_frame(TermFrame::Resize { cols, rows }).await
    }

    /// A machine that waits for this page to read on hears nothing else, so
    /// it is told that no one will. `next` holds the lock while it reads.
    pub async fn close(&self) -> Result<(), JsError> {
        if let Ok(mut g) = self.recv.try_lock() {
            let _ = g.0.stop(0u32.into());
        }
        self.send.lock().await.finish().map_err(err)
    }
}

impl Term {
    async fn send_frame(&self, f: TermFrame) -> Result<(), JsError> {
        self.send
            .lock()
            .await
            .write_all(&f.encode())
            .await
            .map_err(err)
    }
}

#[wasm_bindgen]
pub struct Tunnel {
    recv: Mutex<(RecvStream, Vec<u8>)>,
    send: Mutex<SendStream>,
}

#[wasm_bindgen]
impl Tunnel {
    /// The next bytes from the port, or `undefined` at the end.
    pub async fn read(&self) -> Result<Option<Vec<u8>>, JsError> {
        let mut g = self.recv.lock().await;
        let (recv, early) = &mut *g;
        if !early.is_empty() {
            return Ok(Some(std::mem::take(early)));
        }
        let mut buf = vec![0u8; 64 * 1024];
        Ok(recv.read(&mut buf).await.map_err(err)?.map(|n| {
            buf.truncate(n);
            buf
        }))
    }

    pub async fn write(&self, bytes: Vec<u8>) -> Result<(), JsError> {
        self.send.lock().await.write_all(&bytes).await.map_err(err)
    }

    /// Abandons the tunnel: dined closes its end and frees the slot.
    pub async fn close(&self) -> Result<(), JsError> {
        self.send.lock().await.reset(0u32.into()).map_err(err)
    }

    /// Ends the request side. The port's reply keeps coming.
    pub async fn finish(&self) -> Result<(), JsError> {
        self.send.lock().await.finish().map_err(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::NamedGroup;

    fn group(conn: &Connection) -> Option<NamedGroup> {
        conn.handshake_data()?
            .downcast::<noq_proto::crypto::rustls::HandshakeData>()
            .ok()?
            .negotiated_key_exchange_group
    }

    /// The app's connection to a machine, and the machine's to it. The
    /// endpoints are kept, for the connection to last.
    async fn connected() -> (Connection, Connection, [Endpoint; 2]) {
        let machine = Endpoint::builder(presets::Empty)
            .crypto_provider(dine_tls::provider())
            .relay_mode(RelayMode::Disabled)
            .alpns(vec![CLIENT_ALPN.to_vec()])
            .bind()
            .await
            .unwrap();
        let relay: RelayUrl = "https://relay.example.invalid./".parse().unwrap();
        let app = bind(SecretKey::generate(), relay).await.unwrap();
        let mut addr = EndpointAddr::new(machine.id());
        for s in machine.bound_sockets().into_iter().filter(|s| s.is_ipv4()) {
            addr = addr.with_ip_addr(([127, 0, 0, 1], s.port()).into());
        }
        let accept = async { machine.accept().await.unwrap().await.unwrap() };
        let connect = async { app.connect(addr, CLIENT_ALPN).await.unwrap() };
        let (theirs, conn) = tokio::join!(accept, connect);
        (conn, theirs, [machine, app])
    }

    /// The app's connection to a machine on the current build is
    /// post-quantum (docs/notes/post-quantum.md). Natively here; the wasm
    /// build runs the same code.
    #[tokio::test]
    async fn the_apps_connection_to_a_machine_is_x25519mlkem768() {
        let (conn, theirs, _ends) = connected().await;
        assert_eq!(group(&conn), Some(NamedGroup::X25519MLKEM768));
        assert_eq!(group(&theirs), Some(NamedGroup::X25519MLKEM768));
    }

    /// A page may stop reading a terminal's output, and the machine then
    /// waits for it. Closing the terminal ends that wait, though the page
    /// still holds it.
    #[tokio::test]
    async fn closing_a_terminal_that_was_not_read_ends_the_machines_wait() {
        let (conn, theirs, _ends) = connected().await;
        let machine = tokio::spawn(async move {
            let (mut send, _recv) = theirs.accept_bi().await.unwrap();
            while send.write_all(&[0; 64 * 1024]).await.is_ok() {}
        });
        let (mut send, recv) = conn.open_bi().await.unwrap();
        send.write_all(b"hello").await.unwrap();
        let term = Term {
            recv: Mutex::new((recv, TermDecoder::default())),
            send: Mutex::new(send),
        };
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(!machine.is_finished());
        assert!(term.close().await.is_ok());
        let ended = tokio::time::timeout(std::time::Duration::from_secs(5), machine).await;
        ended.expect("the machine still waits").unwrap();
    }
}
