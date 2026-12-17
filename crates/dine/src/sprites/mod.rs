//! A client for the Fly.io Sprites 2 API (docs/design/sprites.md).
//!
//! It only ever touches Sprites named `dine-...`, and never creates one
//! while `MAX` of them exist. The token is sent in the `Authorization`
//! header only, and no error it returns quotes a request's headers.

pub mod backend;
#[cfg(test)]
pub mod fake;
#[cfg(test)]
mod tests;

/// Every Sprite dine makes is named with this, and it touches no other.
pub const PREFIX: &str = "dine-";
/// At most this many `dine-` Sprites exist at once, whatever their state.
pub const MAX: usize = 3;
pub const API: &str = "https://api.sprites.dev";
const VERSION: &str = "2026-12-01";

pub struct Sprites {
    http: reqwest::Client,
    base: String,
    token: String,
    creating: tokio::sync::Mutex<()>,
}

/// The Fly.io token dined makes Sprites with: the fleet's vault
/// credential `fly`, used only on the control plane and only while
/// `DINE_SPRITES=1` is set for its dined (`enabled`).
pub fn token_from(
    enabled: bool,
    control_plane: bool,
    vault: &[crate::vault::Credential],
) -> anyhow::Result<String> {
    anyhow::ensure!(
        enabled,
        "Sprites are off on this machine; they are switched on with DINE_SPRITES=1 for dined"
    );
    anyhow::ensure!(
        control_plane,
        "Sprites are run by the fleet's control plane; start the agent there (--on fly)"
    );
    vault
        .iter()
        .find(|c| c.name == crate::policy::FLY_CREDENTIAL)
        .map(|c| c.value.clone())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no Fly.io token: add one scoped to Sprites named dine- with `dine cred add fly` on the control plane"
            )
        })
}

/// The most a Sprite may be awake in one UTC day before dined stops it
/// (docs/design/sprites.md, Awake mid-turn).
pub const AWAKE_PER_DAY: Duration = Duration::from_secs(8 * 3600);

/// How long one Sprite has been seen awake today.
#[derive(Default)]
pub struct Awake {
    day: u64,
    secs: u64,
}

impl Awake {
    /// Adds `awake` seen at `now_secs` (Unix seconds); true once today's
    /// total is past `AWAKE_PER_DAY`.
    pub fn add(&mut self, now_secs: u64, awake: Duration) -> bool {
        let day = now_secs / 86_400;
        if day != self.day {
            (self.day, self.secs) = (day, 0);
        }
        self.secs = self.secs.saturating_add(awake.as_secs());
        self.secs > AWAKE_PER_DAY.as_secs()
    }
}

/// What `dine sprite-pipe` is told on the first line of its stdin: where
/// to connect, with what token, and what to run. On stdin, so the token is
/// in no argument and no environment another process could read.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct PipeOrders {
    pub base: String,
    pub token: String,
    pub sprite: String,
    #[serde(flatten)]
    pub command: Command,
}

/// A command to run in a Sprite. Its every part travels in a URL, so none
/// may hold a secret.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Command {
    /// The user it runs as; None: the image's default user.
    pub user: Option<String>,
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: Vec<(String, String)>,
}

impl Command {
    pub fn new(argv: &[&str]) -> Command {
        Command {
            argv: argv.iter().map(|a| a.to_string()).collect(),
            ..Command::default()
        }
    }
}

/// `dine sprite-pipe`: reads its orders from the first line of `input`,
/// then pipes the rest of `input` to the command and its stdout to
/// `output`. Answers the command's exit status.
pub async fn run_pipe(
    input: impl tokio::io::AsyncRead + Unpin,
    output: impl tokio::io::AsyncWrite + Unpin,
) -> anyhow::Result<i32> {
    use tokio::io::AsyncBufReadExt;
    let mut input = tokio::io::BufReader::new(input);
    let mut line = Vec::new();
    (&mut input)
        .take(64 << 10)
        .read_until(b'\n', &mut line)
        .await?;
    let o: PipeOrders = serde_json::from_slice(&line)
        .map_err(|e| anyhow::anyhow!("sprite-pipe: no orders on the first line of stdin: {e}"))?;
    let s = Sprites::new(&o.base, o.token)?;
    s.pipe(&o.sprite, &o.command, input, output, tokio::io::stderr())
        .await
}

use tokio::io::AsyncReadExt as _;

/// What a Sprite is doing, as dine shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    /// Warm, suspended or cold: it wakes on the next exec or start.
    Asleep,
    /// In error, or being deleted.
    Broken,
    Gone,
}

/// A command run to the end.
#[derive(Debug)]
pub struct Ran {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// A new Sprite's size.
#[derive(Clone, Copy, Debug)]
pub struct Size {
    pub cpus: u32,
    pub memory_mib: u32,
}

impl Sprites {
    /// A client of the Sprites API at `base` (`API` but in tests).
    pub fn new(base: &str, token: String) -> anyhow::Result<Sprites> {
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(crate::push::tls_config()?)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(15))
            .build()?;
        Ok(Sprites {
            http,
            base: base.trim_end_matches('/').to_owned(),
            token,
            creating: tokio::sync::Mutex::new(()),
        })
    }

    /// Creates and starts Sprite `name` (from `image`, else Fly's base
    /// image): no labels, its URL private to the organization, suspended
    /// when idle for 5 minutes.
    pub async fn create(&self, name: &str, size: Size, image: Option<&str>) -> anyhow::Result<()> {
        let name = dine_name(name)?;
        // One create at a time, so two cannot both see room for one more.
        let _one = self.creating.lock().await;
        let have = self.list().await?.len();
        anyhow::ensure!(
            have < MAX,
            "{have} Sprites named {PREFIX}... exist; dine keeps at most {MAX} Sprites. Remove one (dine rm) first"
        );
        let mut body = serde_json::json!({
            "name": name,
            "url_settings": {"auth": "sprite"},
            "config": {
                "max_cpus": size.cpus,
                "max_ram_gb": f64::from(size.memory_mib) / 1024.0,
                "auto_idle": "suspend",
                "idle_timeout_ms": IDLE_TIMEOUT_MS,
            },
        });
        if let Some(image) = image {
            body["config"]["image_url"] = image.into();
        }
        self.send(
            reqwest::Method::POST,
            "/v1/sprites",
            Some(body),
            CREATE_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    /// Deletes Sprite `name`. One already gone counts as deleted.
    pub async fn delete(&self, name: &str) -> anyhow::Result<()> {
        let name = dine_name(name)?;
        match self
            .send(
                reqwest::Method::DELETE,
                &format!("/v1/sprites/{name}"),
                None,
                SHORT,
            )
            .await
        {
            Err(e) if is_status(&e, 404) => Ok(()),
            r => r.map(drop),
        }
    }

    /// Reads Sprite `name`'s state. Reading does not wake it.
    pub async fn state(&self, name: &str) -> anyhow::Result<State> {
        let name = dine_name(name)?;
        let v = match self
            .send(
                reqwest::Method::GET,
                &format!("/v1/sprites/{name}"),
                None,
                SHORT,
            )
            .await
        {
            Err(e) if is_status(&e, 404) => return Ok(State::Gone),
            r => r?.json_value().await?,
        };
        Ok(match v["status"].as_str().unwrap_or("") {
            "running" => State::Running,
            "warm" | "suspended" | "cold" => State::Asleep,
            _ => State::Broken,
        })
    }

    /// Runs `argv` in Sprite `name` to the end (waking it), killed after
    /// `timeout` (at most 10 minutes, the API's limit). Keeps up to 10 MiB
    /// of each output.
    pub async fn exec(&self, name: &str, argv: &[&str], timeout: Duration) -> anyhow::Result<Ran> {
        let name = dine_name(name)?;
        let ms = timeout.as_millis().clamp(1, EXEC_MAX_MS);
        let body = serde_json::json!({
            "argv": argv,
            "timeout_ms": ms,
            "output_encoding": "base64",
            "stream": false,
            "max_output_bytes": 10 << 20,
        });
        let resp = self
            .send(
                reqwest::Method::POST,
                &format!("/v1/sprites/{name}/exec"),
                Some(body),
                Duration::from_millis(ms as u64) + SHORT,
            )
            .await?;
        let events = events(resp).await?;
        let last = events
            .iter()
            .rev()
            .find(|e| e["type"] == "exec")
            .ok_or_else(|| anyhow::anyhow!("Sprites exec in {name} ended with no exit status"))?;
        let field = |k: &str| -> anyhow::Result<Vec<u8>> {
            let s = last[k].as_str().unwrap_or("");
            Ok(data_encoding::BASE64.decode(s.as_bytes())?)
        };
        Ok(Ran {
            status: last["exit_status"]
                .as_i64()
                .and_then(|s| i32::try_from(s).ok())
                .ok_or_else(|| anyhow::anyhow!("Sprites exec in {name}: no exit status"))?,
            stdout: field("stdout")?,
            stderr: field("stderr")?,
        })
    }

    /// Starts a stopped or suspended Sprite (a suspended one resumes its
    /// processes).
    pub async fn start(&self, name: &str) -> anyhow::Result<()> {
        self.lifecycle(name, "start", serde_json::json!({})).await
    }

    /// Warm-stops it: its processes end, its disk stays.
    pub async fn stop(&self, name: &str) -> anyhow::Result<()> {
        self.lifecycle(name, "stop", serde_json::json!({})).await
    }

    /// Saves its memory and stops it; the next start carries on.
    pub async fn suspend(&self, name: &str) -> anyhow::Result<()> {
        self.lifecycle(name, "suspend", serde_json::json!({})).await
    }

    async fn lifecycle(&self, name: &str, op: &str, body: serde_json::Value) -> anyhow::Result<()> {
        let name = dine_name(name)?;
        let resp = self
            .send(
                reqwest::Method::POST,
                &format!("/v1/sprites/{name}/{op}"),
                Some(body),
                LIFECYCLE_TIMEOUT,
            )
            .await?;
        events(resp).await.map(drop)
    }

    /// Holds it awake for `d` (at most an hour), replacing any lease.
    pub async fn keep_awake(&self, name: &str, d: Duration) -> anyhow::Result<()> {
        let name = dine_name(name)?;
        let ms = d.as_millis().min(3_600_000);
        let body = serde_json::json!({ "duration_ms": ms });
        self.send(
            reqwest::Method::POST,
            &format!("/v1/sprites/{name}/keep-awake"),
            Some(body),
            SHORT,
        )
        .await
        .map(drop)
    }

    /// Ends its keep-awake lease, whoever took it.
    pub async fn release(&self, name: &str) -> anyhow::Result<()> {
        let name = dine_name(name)?;
        self.send(
            reqwest::Method::DELETE,
            &format!("/v1/sprites/{name}/keep-awake"),
            None,
            SHORT,
        )
        .await
        .map(drop)
    }

    /// Writes `bytes` to `path` in the Sprite with `mode`, making missing
    /// directories. The path is sent in the URL, so it must never hold a
    /// secret.
    pub async fn write_file(
        &self,
        name: &str,
        path: &str,
        mode: u32,
        bytes: &[u8],
    ) -> anyhow::Result<()> {
        let name = dine_name(name)?;
        anyhow::ensure!(
            path.starts_with('/'),
            "a Sprite path must be absolute: {path}"
        );
        let url = format!(
            "{}/v1/sprites/{name}/fs/write?{}",
            self.base,
            form_urlencoded::Serializer::new(String::new())
                .append_pair("path", path)
                .append_pair("mode", &format!("{mode:o}"))
                .append_pair("mkdirParents", "true")
                .finish()
        );
        let resp = self
            .http
            .put(url)
            .bearer_auth(&self.token)
            .header("Sprites-Api-Version", VERSION)
            .header("content-type", "application/octet-stream")
            .timeout(LIFECYCLE_TIMEOUT)
            .body(bytes.to_vec())
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("Sprites API fs/write: {}", e.without_url()))?;
        check(resp, "PUT fs/write").await.map(drop)
    }

    /// Runs `command` in Sprite `name` over the exec WebSocket with no TTY:
    /// `input` goes to its stdin and its stdout to `output`, byte for byte,
    /// its stderr to `errors`. Answers its exit status.
    pub async fn pipe(
        &self,
        name: &str,
        command: &Command,
        mut input: impl tokio::io::AsyncRead + Unpin,
        mut output: impl tokio::io::AsyncWrite + Unpin,
        mut errors: impl tokio::io::AsyncWrite + Unpin,
    ) -> anyhow::Result<i32> {
        use tokio::io::AsyncWriteExt;
        use tokio_websockets::Message;
        let name = dine_name(name)?;
        let mut ws = self.exec_socket(name, command).await?;
        let mut buf = vec![0u8; 64 << 10];
        let mut open = true;
        loop {
            tokio::select! {
                n = input.read(&mut buf[1..]), if open => {
                    let n = n?;
                    if n == 0 {
                        open = false;
                        crate::ws::send(&mut ws, Message::binary(vec![STDIN_EOF])).await?;
                    } else {
                        buf[0] = STDIN;
                        crate::ws::send(&mut ws, Message::binary(buf[..=n].to_vec())).await?;
                    }
                }
                m = crate::ws::next(&mut ws) => {
                    let Some(m) = m else {
                        anyhow::bail!("the exec in Sprite {name} ended with no exit status");
                    };
                    let m = m?;
                    if let Some((code, reason)) = m.as_close() {
                        anyhow::bail!(
                            "the exec in Sprite {name} closed with no exit status: {} {reason}",
                            u16::from(code)
                        );
                    }
                    if !m.is_binary() {
                        continue; // session_info
                    }
                    let data: &[u8] = m.as_payload();
                    match data.split_first() {
                        Some((&STDOUT, rest)) => {
                            output.write_all(rest).await?;
                            output.flush().await?;
                        }
                        Some((&STDERR, rest)) => {
                            let _ = errors.write_all(rest).await;
                        }
                        Some((&EXIT, rest)) => {
                            output.flush().await?;
                            return Ok(i32::from(rest.first().copied().unwrap_or(255)));
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    /// Opens the exec WebSocket for `argv`.
    async fn exec_socket(
        &self,
        name: &str,
        command: &Command,
    ) -> anyhow::Result<tokio_websockets::WebSocketStream<Box<dyn crate::client::Stream>>> {
        let (tls, rest) = match self.base.split_once("://") {
            Some(("https", rest)) => (true, rest),
            Some(("http", rest)) => (false, rest),
            _ => anyhow::bail!("a Sprites API address starts with https://"),
        };
        let host = rest.split('/').next().unwrap_or(rest);
        let query = {
            let mut q = form_urlencoded::Serializer::new(String::new());
            for a in &command.argv {
                q.append_pair("cmd", a);
            }
            if let Some(u) = &command.user {
                q.append_pair("user", u);
            }
            for (k, v) in &command.env {
                q.append_pair("env", &format!("{k}={v}"));
            }
            q.finish()
        };
        let uri: hyper::Uri = format!(
            "{}://{host}/v1/sprites/{name}/exec?{query}",
            if tls { "wss" } else { "ws" },
        )
        .parse()?;
        let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
        let server = uri.host().unwrap_or_default().to_owned();
        let tcp = tokio::time::timeout(
            SHORT,
            tokio::net::TcpStream::connect((server.as_str(), port)),
        )
        .await
        .map_err(|_| anyhow::anyhow!("the Sprites API did not answer within 30 s"))??;
        tcp.set_nodelay(true)?;
        let stream: Box<dyn crate::client::Stream> = match tls {
            true => {
                let sni = rustls::pki_types::ServerName::try_from(server)?;
                let config = std::sync::Arc::new(crate::push::tls_config()?);
                Box::new(
                    tokio_rustls::TlsConnector::from(config)
                        .connect(sni, tcp)
                        .await?,
                )
            }
            false => Box::new(tcp),
        };
        let (ws, _) = tokio_websockets::ClientBuilder::from_uri(uri)
            .add_header(
                hyper::header::AUTHORIZATION,
                hyper::header::HeaderValue::from_str(&format!("Bearer {}", self.token))?,
            )?
            .add_header(
                hyper::header::HeaderName::from_static("sprites-api-version"),
                hyper::header::HeaderValue::from_static(VERSION),
            )?
            .connect_on(stream)
            .await
            .map_err(|e| anyhow::anyhow!("the exec WebSocket to Sprite {name}: {e}"))?;
        Ok(ws)
    }

    /// The orders for a `dine sprite-pipe` child running `command` in `name`.
    pub fn orders(&self, name: &str, command: Command) -> anyhow::Result<PipeOrders> {
        Ok(PipeOrders {
            base: self.base.clone(),
            token: self.token.clone(),
            sprite: dine_name(name)?.to_owned(),
            command,
        })
    }

    /// Runs `argv` in `name` as a service called `service`: a process the
    /// Sprite keeps (and suspends with it) whatever socket is open, run
    /// once and not restarted. Replaces a service of that name.
    pub async fn run_service(
        &self,
        name: &str,
        service: &str,
        argv: &[String],
        cwd: &str,
        env: &[(String, String)],
    ) -> anyhow::Result<()> {
        let name = dine_name(name)?;
        anyhow::ensure!(
            !service.is_empty()
                && service.len() <= 63
                && !service.starts_with("sprite")
                && !service.contains("--")
                && service
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "not a Sprites service name: {service:?}"
        );
        let env: serde_json::Map<String, serde_json::Value> = env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone().into()))
            .collect();
        let body = serde_json::json!({
            "process": {"argv": argv, "cwd": cwd, "env": env},
            "restart": "never",
        });
        let resp = self
            .send(
                reqwest::Method::PUT,
                &format!("/v1/sprites/{name}/services/{service}"),
                Some(body),
                LIFECYCLE_TIMEOUT,
            )
            .await?;
        events(resp).await.map(drop)
    }

    /// The ids of the service grants that reach Sprite `name`: through
    /// which it may call other Sprites, or they it, as its own list and its
    /// discovery view both say.
    pub async fn grants(&self, name: &str) -> anyhow::Result<Vec<String>> {
        let name = dine_name(name)?;
        let own = self
            .get_json(&format!("/v1/sprites/{name}/service-grants"))
            .await?;
        let seen = self
            .get_json(&format!("/v1/sprites/{name}/discovery"))
            .await?;
        let mut ids: Vec<String> = [
            &own["data"]["source"],
            &own["data"]["target"],
            &seen["data"]["service_grants"],
        ]
        .into_iter()
        .flat_map(|v| v.as_array().cloned().unwrap_or_default())
        .map(|g| g["id"].as_str().unwrap_or("(no id)").to_owned())
        .collect();
        ids.sort();
        ids.dedup();
        Ok(ids)
    }

    /// When the keep-awake lease on `name` ends, in Unix milliseconds; None
    /// when none is held.
    pub async fn lease(&self, name: &str) -> anyhow::Result<Option<u64>> {
        let name = dine_name(name)?;
        let v = self
            .get_json(&format!("/v1/sprites/{name}/keep-awake"))
            .await?;
        Ok(v["keep_awake_until_ms"].as_u64())
    }

    async fn get_json(&self, path: &str) -> anyhow::Result<serde_json::Value> {
        self.send(reqwest::Method::GET, path, None, SHORT)
            .await?
            .json_value()
            .await
    }

    /// The names of every `dine-` Sprite, in any state.
    pub async fn list(&self) -> anyhow::Result<Vec<String>> {
        let mut names = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut path = format!("/v1/sprites?prefix={PREFIX}&max_results=500");
            if let Some(t) = &token {
                path.push_str("&continuation_token=");
                path.extend(form_urlencoded::byte_serialize(t.as_bytes()));
            }
            let v: serde_json::Value = self
                .send(reqwest::Method::GET, &path, None, SHORT)
                .await?
                .json_value()
                .await?;
            for s in v["sprites"].as_array().into_iter().flatten() {
                if let Some(n) = s["name"].as_str().filter(|n| n.starts_with(PREFIX)) {
                    names.push(n.to_owned());
                }
            }
            token = v["next_continuation_token"].as_str().map(String::from);
            if v["has_more"] != true || token.is_none() || names.len() > 10_000 {
                return Ok(names);
            }
        }
    }

    /// One request; a non-2xx answer becomes an error that quotes only the
    /// status and the API's error code and message, never a header.
    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<serde_json::Value>,
        timeout: Duration,
    ) -> anyhow::Result<reqwest::Response> {
        let mut req = self
            .http
            .request(method.clone(), format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .header("Sprites-Api-Version", VERSION)
            .timeout(timeout);
        if let Some(b) = body {
            req = req
                .header("content-type", "application/json")
                .body(b.to_string());
        }
        let resp = req
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("Sprites API {method} {path}: {}", e.without_url()))?;
        // The path without its query: a continuation token is no one's business.
        let what = format!("{method} {}", path.split('?').next().unwrap_or(path));
        check(resp, &what).await
    }
}

/// A non-2xx answer as an error that quotes only the status and the API's
/// error code, never a header or the body's message.
async fn check(resp: reqwest::Response, what: &str) -> anyhow::Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let text = resp.text().await.unwrap_or_default();
    Err(ApiError {
        status: status.as_u16(),
        code: error_code(&text),
        what: what.to_owned(),
    }
    .into())
}

/// Start, stop and suspend stream until done; a stop waits up to 30 s for
/// the guest, a start for a repair that can take minutes.
const LIFECYCLE_TIMEOUT: Duration = Duration::from_secs(600);
const SHORT: Duration = Duration::from_secs(30);

fn is_status(e: &anyhow::Error, status: u16) -> bool {
    e.downcast_ref::<ApiError>()
        .is_some_and(|a| a.status == status)
}

/// A JSON answer body, read with a cap.
trait JsonValue {
    async fn json_value(self) -> anyhow::Result<serde_json::Value>;
}

impl JsonValue for reqwest::Response {
    async fn json_value(self) -> anyhow::Result<serde_json::Value> {
        let bytes = self.bytes().await?;
        anyhow::ensure!(bytes.len() <= 8 << 20, "Sprites API answer too large");
        Ok(serde_json::from_slice(&bytes)?)
    }
}

/// The longest an exec over HTTP may run.
const EXEC_MAX_MS: u128 = 600_000;

/// The events of an NDJSON answer. One of type `error` (an operation that
/// failed after the answer began, still 200) fails the whole call.
async fn events(resp: reqwest::Response) -> anyhow::Result<Vec<serde_json::Value>> {
    let bytes = resp.bytes().await?;
    anyhow::ensure!(bytes.len() <= 64 << 20, "Sprites API answer too large");
    let mut out = Vec::new();
    for line in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let v: serde_json::Value = serde_json::from_slice(line)?;
        if v["type"] == "error" {
            let code = error_code(&v.to_string());
            anyhow::bail!("Sprites API: {code}");
        }
        out.push(v);
    }
    Ok(out)
}

/// The exec WebSocket's stream bytes, without a TTY.
const STDIN: u8 = 0;
const STDOUT: u8 = 1;
const STDERR: u8 = 2;
const EXIT: u8 = 3;
const STDIN_EOF: u8 = 4;

const IDLE_TIMEOUT_MS: u64 = 300_000;
/// A create returns once the Sprite runs, which can take minutes for an image.
const CREATE_TIMEOUT: Duration = Duration::from_secs(600);

use std::time::Duration;

/// A refused Sprites API call.
#[derive(Debug, thiserror::Error)]
#[error("Sprites API {what} answered {status}: {code}")]
pub struct ApiError {
    pub status: u16,
    pub code: String,
    what: String,
}

/// The `code` of a Sprites error body (`{"error": {"code": ...}}`, or a
/// bare `error` string), cut short, or "unknown".
fn error_code(body: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let code = v["error"]["code"]
        .as_str()
        .or(v["error"].as_str())
        .or(v["code"].as_str())
        .unwrap_or("unknown");
    code.chars().take(80).collect()
}

/// `name` when it is one of dine's: refuses every other name before any
/// request is made.
fn dine_name(name: &str) -> anyhow::Result<&str> {
    anyhow::ensure!(
        name.starts_with(PREFIX)
            && name.len() > PREFIX.len()
            && name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !name.contains("--"),
        "dine only touches Sprites named {PREFIX}... (lowercase letters, digits and single dashes), not {name:?}"
    );
    Ok(name)
}
