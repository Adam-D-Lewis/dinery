//! Voice (docs/voice.md): the fleet's speech servers, kept on the control
//! plane with no secrets, each person's choice of voices, and the voice
//! stream, served by dined on the speech machine. The app streams its
//! microphone here; dined finds the owner's turns (or lets a realtime
//! server do it), asks the speech-to-text engine for the words, and asks
//! the text-to-speech engine for each sentence the app wants said,
//! streaming the audio back as it comes. Every engine is on the owner's
//! own network (`crate::speech::local_addr`), and no audio is kept.

use super::Daemon;
use crate::authz::Principal;
use crate::client::Stream;
use crate::dictation::Dictating;
use crate::speech::{self, TurnStep, Turns, WavStream};
use crate::wire::write_frame;
use dine_proto::voice::{
    Control, ListenApi, MIC_RATE, SPEECH_RATE, VoiceCheck, VoiceDecoder, VoiceEvent, VoiceFrame,
    VoicePrefs, VoiceSettings, VoiceStatus,
};
use dine_proto::{MachineInfo, Request, Response};
use hyper::http;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio_websockets::{ClientBuilder, Message, WebSocketStream};

const SETTINGS_DOC: &str = "voice";
const PREFS_DOC: &str = "voice-prefs";
/// The longest text one Speak may ask for.
pub const MAX_SPEAK: usize = 2000;
/// Speech audio per frame to the app.
const SPEECH_PIECE: usize = 32 * 1024;
/// A stream the app has sent nothing on for this long has been left: the
/// microphone sends 80 ms chunks without pause.
const APP_IDLE: Duration = Duration::from_secs(60);
/// How long an engine may take before its words or first audio.
const ENGINE_WAIT: Duration = Duration::from_secs(30);
const PREVIEW_TEXT: &str = "Hello. This is how I sound when I read an answer to you.";
const CHECK_TEXT: &str = "The tests passed and the change is pushed.";

/// The settings as kept: `None` inside means an owner turned voice off;
/// no document at all means nobody set anything, so the defaults apply.
#[derive(serde::Serialize, serde::Deserialize)]
struct Kept {
    settings: Option<VoiceSettings>,
}

fn saved(db: &crate::state::Db) -> anyhow::Result<Option<VoiceSettings>> {
    Ok(match db.doc_get::<Kept>(SETTINGS_DOC)? {
        Some(k) => k.settings,
        None => Some(VoiceSettings::default()),
    })
}

/// Whether a speech server's host is this machine itself.
fn loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Previews by engine address and voice: one request per voice.
fn previews() -> &'static Mutex<HashMap<String, Arc<String>>> {
    static P: OnceLock<Mutex<HashMap<String, Arc<String>>>> = OnceLock::new();
    P.get_or_init(Default::default)
}

impl Daemon {
    /// The fleet's voice settings: from the database on the control plane,
    /// else asked of it.
    /// With none saved, the defaults (`VoiceSettings::default`); None only
    /// when an owner turned voice off.
    async fn voice_settings(&self) -> anyhow::Result<Option<VoiceSettings>> {
        if let Some(db) = self.db.as_ref() {
            return saved(db);
        }
        match self.ask_cp_ok(&Request::VoiceGet).await? {
            Response::Voice { voice } => Ok(voice.settings),
            other => anyhow::bail!("unexpected answer {other:?}"),
        }
    }

    /// The settings, and the machine that serves speech when it is not
    /// this one: the machine they name, else the control plane, which is
    /// on the owner's own network more often than a worker away from home.
    async fn speech_route(&self) -> anyhow::Result<(VoiceSettings, Option<MachineInfo>)> {
        let Some(s) = self.voice_settings().await? else {
            anyhow::bail!("an owner turned voice off in Settings > Connectors > Speech");
        };
        let me = self.identity.public().to_string();
        let to = match s.machine.as_str() {
            "" => self.control_plane().filter(|cp| cp.id != me),
            m if m == me => None,
            m => Some(
                self.other_machines()
                    .into_iter()
                    .find(|o| o.id == m)
                    .ok_or_else(|| anyhow::anyhow!("the speech machine {m} is not in this fleet any more: choose another in Settings > Connectors > Speech"))?,
            ),
        };
        Ok((s, to))
    }

    /// The settings, when this machine serves speech.
    async fn speech_here(&self) -> anyhow::Result<VoiceSettings> {
        let (s, to) = self.speech_route().await?;
        if let Some(m) = to {
            anyhow::bail!("ask {}: it serves speech", m.name);
        }
        Ok(s)
    }

    /// `req` answered by the machine that serves speech, here or there.
    pub(super) async fn on_speech_machine(&self, req: Request) -> anyhow::Result<Response> {
        match self.speech_route().await? {
            (_, Some(m)) => self.ask_peer(&m, &req).await,
            (_, None) => match req {
                Request::VoiceVoices => self.voice_voices().await,
                Request::VoicePreview { voice } => self.voice_preview(&voice).await,
                Request::VoiceCheck => self.voice_check().await,
                other => anyhow::bail!("not a speech request: {other:?}"),
            },
        }
    }

    /// Whether this machine reaches the speech servers; else, in plain
    /// words, which address it cannot reach and what to do.
    async fn reaches(&self, s: &VoiceSettings) -> Result<(), String> {
        let servers = s
            .listen
            .iter()
            .map(|l| ("speech-to-text", l.url.as_str()))
            .chain(s.speak.server().map(|u| ("text-to-speech", u)));
        for (what, url) in servers {
            if let Err(why) = speech::reach(url).await {
                // On this machine itself there is no firewall to open: none
                // is set up here.
                if dine_proto::voice::local_url(url).is_ok_and(|h| loopback(&h)) {
                    return Err(format!(
                        "{} has no {what} server at {url} ({why}). Run scripts/speech/install.sh on {} (docs/speech-services.md), or set the speech servers in Settings > Connectors > Speech.",
                        self.name(),
                        self.name()
                    ));
                }
                return Err(format!(
                    "{} cannot reach the {what} server at {url} ({why}). Let dined on {} reach that address (its firewall), or choose a machine on that network in Settings > Connectors > Speech.",
                    self.name(),
                    self.name()
                ));
            }
        }
        Ok(())
    }

    pub(super) fn voice_get(&self, p: &Principal) -> anyhow::Result<Response> {
        let db = self.db.as_ref().ok_or_else(|| {
            anyhow::anyhow!("voice settings are kept on the fleet's control plane")
        })?;
        let settings = saved(db)?;
        let prefs = match super::notify::subject_of(p) {
            Ok(who) => db
                .doc_get::<VoicePrefs>(&format!("{PREFS_DOC}/{who}"))?
                .unwrap_or_default(),
            Err(_) => VoicePrefs::default(),
        };
        let editable =
            crate::authz::authorize(p, &Request::VoiceSet { settings: None }, super::now());
        Ok(Response::Voice {
            voice: VoiceStatus {
                settings,
                editable,
                prefs,
            },
        })
    }

    pub(super) fn voice_set(&self, settings: Option<VoiceSettings>) -> anyhow::Result<Response> {
        let db = self.db.as_ref().ok_or_else(|| {
            anyhow::anyhow!("voice settings are kept on the fleet's control plane")
        })?;
        if let Some(s) = &settings {
            s.check().map_err(anyhow::Error::msg)?;
        }
        db.doc_put(SETTINGS_DOC, &Kept { settings })?;
        previews().lock().unwrap().clear();
        Ok(Response::Ok)
    }

    pub(super) fn voice_prefs_set(
        &self,
        p: &Principal,
        prefs: VoicePrefs,
    ) -> anyhow::Result<Response> {
        let db = self.db.as_ref().ok_or_else(|| {
            anyhow::anyhow!("voice choices are kept on the fleet's control plane")
        })?;
        prefs.check().map_err(anyhow::Error::msg)?;
        let who = super::notify::subject_of(p)?;
        db.doc_put(&format!("{PREFS_DOC}/{who}"), &prefs)?;
        Ok(Response::Ok)
    }

    async fn voice_voices(&self) -> anyhow::Result<Response> {
        let s = self.speech_here().await?;
        // The browser's voices are the device's own: the app lists them.
        let Some(url) = s.speak.server() else {
            return Ok(Response::VoiceVoices { voices: Vec::new() });
        };
        let http = speech::client_for(url, ENGINE_WAIT).await?;
        Ok(Response::VoiceVoices {
            voices: speech::voices(&http, &s.speak).await?,
        })
    }

    async fn voice_preview(&self, voice: &str) -> anyhow::Result<Response> {
        let s = self.speech_here().await?;
        browser_speaks(&s)?;
        let key = format!("{:?} {} {voice}", s.speak.api, s.speak.url);
        if let Some(a) = previews().lock().unwrap().get(&key).cloned() {
            return Ok(Response::VoicePreview {
                audio: (*a).clone(),
            });
        }
        let http = speech::client_for(&s.speak.url, ENGINE_WAIT).await?;
        let (pcm, _, _) = say_all(&http, &s, PREVIEW_TEXT, voice).await?;
        let audio = data_encoding::BASE64.encode(&pcm);
        previews()
            .lock()
            .unwrap()
            .insert(key, Arc::new(audio.clone()));
        Ok(Response::VoicePreview { audio })
    }

    /// Speaks a sentence, then hears it back, timing each engine.
    async fn voice_check(&self) -> anyhow::Result<Response> {
        let s = self.speech_here().await?;
        self.reaches(&s).await.map_err(anyhow::Error::msg)?;
        browser_speaks(&s)?;
        let http = speech::client_for(&s.speak.url, ENGINE_WAIT).await?;
        let (pcm, first, total) = say_all(&http, &s, CHECK_TEXT, &s.speak.voice).await?;
        let audio_ms = (pcm.len() / 2) as u64 * 1000 / u64::from(SPEECH_RATE);
        let (listen_ms, heard) = match s.listen.as_ref().map(|l| l.api) {
            Some(ListenApi::Transcriptions) => {
                let listen = s.listen.as_ref().expect("matched");
                let at16 =
                    speech::Resampler::new(SPEECH_RATE, MIC_RATE).push(&speech::samples(&pcm));
                let http = speech::client_for(&listen.url, ENGINE_WAIT).await?;
                let t = Instant::now();
                let text = speech::transcribe(&http, listen, &at16, false).await?;
                (Some(t.elapsed().as_millis() as u64), Some(text))
            }
            // A realtime server, or the browser, is timed by talking in the app.
            _ => (None, None),
        };
        Ok(Response::VoiceCheck {
            check: VoiceCheck {
                speak_first_ms: first,
                speak_total_ms: total,
                audio_ms,
                listen_ms,
                heard,
            },
        })
    }

    /// Serves a voice stream until the app or an engine ends it, or pipes
    /// it to the machine that serves speech.
    pub async fn voice_stream(&self, mut app: impl Stream, dictate: bool) -> anyhow::Result<()> {
        let route = match self.speech_route().await {
            Ok(r) => r,
            Err(e) => {
                let message = format!("{e:#}");
                return write_frame(&mut app, &Response::Error { message }).await;
            }
        };
        if let (_, Some(m)) = route {
            return self.voice_pipe(app, &m, dictate).await;
        }
        let opened = async {
            let s = route.0;
            self.reaches(&s).await.map_err(anyhow::Error::msg)?;
            let speak = match s.speak.server() {
                Some(url) => Some(speech::client_for(url, ENGINE_WAIT).await?),
                None => None,
            };
            let listen = match &s.listen {
                None => Listen::Browser,
                Some(l) if l.api == ListenApi::Transcriptions && dictate => Listen::Dictate {
                    http: speech::client_for(&l.url, ENGINE_WAIT).await?,
                    engine: l.clone(),
                    d: Box::default(),
                },
                Some(l) if l.api == ListenApi::Transcriptions => Listen::Turns {
                    http: speech::client_for(&l.url, ENGINE_WAIT).await?,
                    engine: l.clone(),
                },
                Some(l) => Listen::Realtime {
                    ws: Box::new(realtime(l, s.end_of_turn_ms()).await?),
                },
            };
            anyhow::Ok((s, speak, listen))
        };
        let (settings, speak, listen) = match opened.await {
            Ok(o) => o,
            Err(e) => {
                let message = format!("{e:#}");
                return write_frame(&mut app, &Response::Error { message }).await;
            }
        };
        tracing::info!(
            "voice: a stream opened; speech from {:?} at {}, hearing {}",
            settings.speak.api,
            settings.speak.url,
            settings
                .listen
                .as_ref()
                .map_or("in the browser".to_owned(), |l| l.url.clone())
        );
        write_frame(&mut app, &Response::Ok).await?;
        let speaker = Speaker {
            http: speak,
            settings: settings.clone(),
            machine: self.name(),
        };
        relay(app, listen, settings, speaker).await
    }

    /// Carries the app's voice stream to `m`, which serves speech, and back.
    async fn voice_pipe(
        &self,
        mut app: impl Stream,
        m: &MachineInfo,
        dictate: bool,
    ) -> anyhow::Result<()> {
        let opened = async {
            let conn = tokio::time::timeout(
                Duration::from_secs(10),
                self.dial(m, crate::net::FLEET_ALPN),
            )
            .await
            .map_err(|_| anyhow::anyhow!("{} did not answer", m.name))??;
            let (send, recv) = conn.open_bi().await?;
            let mut up = tokio::io::join(recv, send);
            write_frame(&mut up, &Request::VoiceStream { dictate }).await?;
            let reply: Response = crate::wire::read_frame(&mut up).await?;
            anyhow::Ok((conn, up, reply))
        };
        let (conn, mut up, reply) = match opened.await {
            Ok(o) => o,
            Err(e) => {
                let message = format!(
                    "{} serves speech, but {} cannot reach it: {e:#}",
                    m.name,
                    self.name()
                );
                return write_frame(&mut app, &Response::Error { message }).await;
            }
        };
        tracing::info!(
            "voice: a stream passed on to {}, which serves speech",
            m.name
        );
        write_frame(&mut app, &reply).await?;
        if reply == Response::Ok {
            let _ = tokio::io::copy_bidirectional(&mut app, &mut up).await;
        }
        conn.close(0u32.into(), b"done");
        Ok(())
    }
}

/// Refuses what only a text-to-speech server can do when the browser speaks.
fn browser_speaks(s: &VoiceSettings) -> anyhow::Result<()> {
    if s.speak.server().is_none() {
        anyhow::bail!(
            "the browser speaks, on the device, so there is no text-to-speech server to try: set one in Settings > Connectors > Speech"
        );
    }
    Ok(())
}

/// Says `text` and keeps all its audio: the audio, and the milliseconds
/// to its first piece and to its end.
async fn say_all(
    http: &reqwest::Client,
    s: &VoiceSettings,
    text: &str,
    voice: &str,
) -> anyhow::Result<(Vec<u8>, u64, u64)> {
    let t = Instant::now();
    let mut res = tokio::time::timeout(ENGINE_WAIT, speech::speak(http, &s.speak, text, voice))
        .await
        .map_err(|_| anyhow::anyhow!("the text-to-speech server did not answer within 30 s"))??;
    let mut w = WavStream::default();
    let mut pcm = Vec::new();
    let mut first = None;
    while let Some(chunk) = res.chunk().await? {
        let got = w.push(&chunk)?;
        if !got.is_empty() {
            first.get_or_insert(t.elapsed().as_millis() as u64);
        }
        pcm.extend(got);
    }
    if pcm.is_empty() {
        anyhow::bail!("the text-to-speech server sent no audio");
    }
    Ok((pcm, first.unwrap_or(0), t.elapsed().as_millis() as u64))
}

/// Opens the realtime transcription WebSocket and starts its session.
async fn realtime(
    l: &dine_proto::voice::ListenEngine,
    end_ms: u32,
) -> anyhow::Result<WebSocketStream<Box<dyn Stream>>> {
    let (host, addr) = speech::local_addr(&l.url).await?;
    let url = speech::realtime_url(l);
    let uri: http::Uri = url.parse()?;
    let tcp = tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(addr))
        .await??;
    tcp.set_nodelay(true)?;
    let stream: Box<dyn Stream> = match uri.scheme_str() == Some("wss") {
        true => {
            let name = rustls::pki_types::ServerName::try_from(host)?;
            let config = Arc::new(crate::push::tls_config()?);
            Box::new(
                tokio_rustls::TlsConnector::from(config)
                    .connect(name, tcp)
                    .await?,
            )
        }
        false => Box::new(tcp),
    };
    let (mut ws, _) = ClientBuilder::from_uri(uri).connect_on(stream).await?;
    crate::ws::send(&mut ws, Message::text(speech::realtime_session(l, end_ms))).await?;
    Ok(ws)
}

enum Listen {
    /// The browser hears: microphone audio is not sent, or is dropped.
    Browser,
    /// dined finds the turns and asks `/audio/transcriptions` for words.
    Turns {
        http: reqwest::Client,
        engine: dine_proto::voice::ListenEngine,
    },
    Realtime {
        ws: Box<WebSocketStream<Box<dyn Stream>>>,
    },
    /// Dictation: the words of the audio so far, asked for again and again
    /// (crate::dictation), with no turns.
    Dictate {
        http: reqwest::Client,
        engine: dine_proto::voice::ListenEngine,
        d: Box<Dictating>,
    },
}

/// What the speaker is asked: an id, the text, the voice (None: the default).
type Said = (u32, String, Option<String>);

/// Asks the text-to-speech engine for each sentence in turn.
#[derive(Clone)]
struct Speaker {
    /// None when the browser speaks: the app does not ask dined then.
    http: Option<reqwest::Client>,
    settings: VoiceSettings,
    /// This machine's name, for errors.
    machine: String,
}

impl Speaker {
    async fn run(self, mut queue: mpsc::UnboundedReceiver<Said>, out: mpsc::Sender<VoiceFrame>) {
        while let Some((id, text, voice)) = queue.recv().await {
            let voice = voice.unwrap_or_else(|| self.settings.speak.voice.clone());
            if let Err(e) = self.say(id, &text, &voice, &out).await {
                tracing::warn!(
                    "voice: could not speak with {}: {e:#}",
                    self.settings.speak.url
                );
                let message = speech::plain_failure(
                    &e,
                    &self.machine,
                    "text-to-speech",
                    &self.settings.speak.url,
                );
                let _ = out
                    .send(VoiceFrame::Event(VoiceEvent::Error { message }))
                    .await;
            }
            let _ = out.send(VoiceFrame::Event(VoiceEvent::Spoken { id })).await;
        }
    }

    async fn say(
        &self,
        id: u32,
        text: &str,
        voice: &str,
        out: &mpsc::Sender<VoiceFrame>,
    ) -> anyhow::Result<()> {
        let Some(http) = &self.http else {
            anyhow::bail!("the browser speaks, on the device: dined has no text-to-speech server");
        };
        let asked = speech::speak(http, &self.settings.speak, text, voice);
        let mut res = tokio::time::timeout(ENGINE_WAIT, asked)
            .await
            .map_err(|_| {
                anyhow::anyhow!("the text-to-speech server did not answer within 30 s")
            })??;
        let mut w = WavStream::default();
        while let Some(chunk) = res.chunk().await? {
            let pcm = w.push(&chunk)?;
            for piece in pcm.chunks(SPEECH_PIECE) {
                let f = VoiceFrame::Speech {
                    id,
                    pcm: piece.to_vec(),
                };
                if out.send(f).await.is_err() {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

/// The words of turn `turn` (dictation: of ask `turn`): a partial, or the last.
struct Heard {
    turn: u64,
    last: bool,
    took_ms: u64,
    text: anyhow::Result<String>,
}

/// Asks for the words of `audio` and hands them back on `tx`.
fn ask_words(
    http: reqwest::Client,
    engine: dine_proto::voice::ListenEngine,
    audio: Vec<i16>,
    turn: u64,
    last: bool,
    tx: mpsc::Sender<Heard>,
) {
    tokio::spawn(async move {
        let t = Instant::now();
        let asked = speech::transcribe(&http, &engine, &audio, !last);
        let text = match tokio::time::timeout(ENGINE_WAIT, asked).await {
            Ok(r) => r,
            Err(_) => Err(anyhow::anyhow!("no words within 30 s")),
        };
        let took_ms = t.elapsed().as_millis() as u64;
        let _ = tx
            .send(Heard {
                turn,
                last,
                took_ms,
                text,
            })
            .await;
    });
}

/// Carries the microphone to the engine that hears and its words back,
/// and the speech the app asks for. Hush aborts the speech under way and
/// drops the queue.
async fn relay(
    app: impl Stream,
    mut listen: Listen,
    settings: VoiceSettings,
    speaker: Speaker,
) -> anyhow::Result<()> {
    let (mut from_app, mut to_app) = tokio::io::split(app);
    let start = |out: mpsc::Sender<VoiceFrame>| {
        let (q, rx) = mpsc::unbounded_channel();
        (q, tokio::spawn(speaker.clone().run(rx, out)))
    };
    let (tx, mut out_rx) = mpsc::channel::<VoiceFrame>(64);
    let (mut queue, mut task) = start(tx);
    let (heard_tx, mut heard_rx) = mpsc::channel::<Heard>(8);
    let mut turns = Turns::new(settings.end_of_turn_ms());
    // Each turn has a number; words of an older one are dropped.
    let mut turn: u64 = 0;
    // One partial at a time, paced by how long the last took.
    let mut pace = speech::PartialPace::default();
    // Turn ends whose words are still being asked for, and whether the app
    // waits for them (`Finish`) to be told `Finished`.
    let mut finals: u32 = 0;
    let mut finishing = false;
    let began = Instant::now();
    let ms = move || began.elapsed().as_millis() as u64;
    let mut up = speech::Resampler::new(MIC_RATE, speech::REALTIME_RATE);
    let mut so_far = String::new();
    let mut dec = VoiceDecoder::default();
    let mut buf = vec![0u8; 64 * 1024];
    let mut events: Vec<VoiceEvent> = Vec::new();
    let result = loop {
        for e in events.drain(..) {
            to_app.write_all(&VoiceFrame::Event(e).encode()).await?;
            to_app.flush().await?;
        }
        tokio::select! {
            n = tokio::time::timeout(APP_IDLE, from_app.read(&mut buf)) => {
                let n = match n {
                    Ok(Ok(0)) | Err(_) => break Ok(()),
                    Ok(Ok(n)) => n,
                    Ok(Err(e)) => break Err(e.into()),
                };
                dec.push(&buf[..n]);
                loop {
                    match dec.next_frame() {
                        Ok(None) => break,
                        Ok(Some(VoiceFrame::Mic(pcm))) => match &mut listen {
                            Listen::Browser => {}
                            Listen::Turns { http, engine } => {
                                for step in turns.push(&speech::samples(&pcm)) {
                                    match step {
                                        TurnStep::Started => {
                                            turn += 1;
                                            pace.reset();
                                            events.push(VoiceEvent::Start);
                                        }
                                        TurnStep::Partial(_) if !pace.due(ms()) => {}
                                        TurnStep::Partial(a) => {
                                            pace.asked(ms());
                                            ask_words(http.clone(), engine.clone(), a, turn, false, heard_tx.clone());
                                        }
                                        TurnStep::Ended(a) => {
                                            finals += 1;
                                            ask_words(http.clone(), engine.clone(), a, turn, true, heard_tx.clone());
                                        }
                                    }
                                }
                            }
                            Listen::Dictate { http, engine, d } => {
                                if let Some(a) = d.push(&speech::samples(&pcm)) {
                                    ask_words(http.clone(), engine.clone(), a.audio, a.seq, a.last, heard_tx.clone());
                                }
                            }
                            Listen::Realtime { ws } => {
                                let at24 = up.push(&speech::samples(&pcm));
                                let audio = data_encoding::BASE64.encode(&speech::bytes(&at24));
                                let m = serde_json::json!({ "type": "input_audio_buffer.append", "audio": audio });
                                crate::ws::send(&mut **ws, Message::text(m.to_string())).await?;
                            }
                        },
                        Ok(Some(VoiceFrame::Control(Control::Speak { id, text, voice }))) => {
                            let text: String = text.chars().take(MAX_SPEAK).collect();
                            if !text.trim().is_empty() {
                                let _ = queue.send((id, text, voice));
                            }
                        }
                        Ok(Some(VoiceFrame::Control(Control::Finish))) => {
                            if let Listen::Turns { http, engine } = &listen
                                && let Some(a) = turns.finish()
                            {
                                finals += 1;
                                ask_words(http.clone(), engine.clone(), a, turn, true, heard_tx.clone());
                            }
                            if let Listen::Dictate { http, engine, d } = &mut listen
                                && let Some(a) = d.finish()
                            {
                                finals += 1;
                                ask_words(http.clone(), engine.clone(), a.audio, a.seq, true, heard_tx.clone());
                            }
                            // A realtime server ends its turns itself: what it sent is all.
                            match finals {
                                0 => events.push(VoiceEvent::Finished),
                                _ => finishing = true,
                            }
                        }
                        Ok(Some(VoiceFrame::Control(Control::Hush))) => {
                            task.abort();
                            // A fresh channel: what the old speaker had sent is dropped with it.
                            let (tx, rx) = mpsc::channel(64);
                            out_rx = rx;
                            (queue, task) = start(tx);
                        }
                        Ok(Some(_)) => {}
                        Err(e) => return Err(e.into()),
                    }
                }
            }
            Some(h) = heard_rx.recv() => {
                if let Listen::Dictate { http, engine, d } = &mut listen {
                    let (shown, next) = d.answered(h.turn, h.text.as_deref().ok());
                    events.extend(shown);
                    if let Err(e) = &h.text {
                        events.push(VoiceEvent::Error { message: format!("the speech-to-text server: {e:#}") });
                    }
                    if let Some(a) = next {
                        ask_words(http.clone(), engine.clone(), a.audio, a.seq, a.last, heard_tx.clone());
                    }
                } else {
                    if !h.last && h.turn == turn {
                        pace.answered(ms(), h.took_ms);
                    }
                    match h.text {
                        Ok(_) if h.turn != turn => {}
                        // A partial that arrives after its turn ended says nothing new.
                        Ok(_) if !h.last && !turns.in_turn() => {}
                        Ok(text) if h.last => events.push(VoiceEvent::Turn { text }),
                        Ok(text) if !text.is_empty() => events.push(VoiceEvent::Partial { text, tail: String::new() }),
                        Ok(_) => {}
                        Err(e) => events.push(VoiceEvent::Error { message: format!("the speech-to-text server: {e:#}") }),
                    }
                }
                if h.last {
                    finals -= 1;
                    if finishing && finals == 0 {
                        finishing = false;
                        events.push(VoiceEvent::Finished);
                    }
                }
            }
            m = next_ws(&mut listen) => match m {
                Some(Ok(m)) if m.is_text() => {
                    if let Some(e) = m.as_text().and_then(|t| speech::realtime_event(t, &mut so_far)) {
                        events.push(e);
                    }
                }
                Some(Ok(m)) if m.is_ping() || m.is_pong() || m.is_binary() => {}
                Some(Ok(_)) | None => {
                    let e = VoiceEvent::Error { message: "the speech-to-text server ended the stream".into() };
                    let _ = to_app.write_all(&VoiceFrame::Event(e).encode()).await;
                    break Ok(());
                }
                Some(Err(e)) => {
                    let e = VoiceEvent::Error { message: format!("the speech-to-text server: {e}") };
                    let _ = to_app.write_all(&VoiceFrame::Event(e).encode()).await;
                    break Ok(());
                }
            },
            Some(f) = out_rx.recv() => {
                to_app.write_all(&f.encode()).await?;
                to_app.flush().await?;
            }
        }
    };
    task.abort();
    result
}

/// The realtime server's next message; never, for dined's own turns.
async fn next_ws(listen: &mut Listen) -> Option<Result<Message, tokio_websockets::Error>> {
    match listen {
        Listen::Realtime { ws } => crate::ws::next(&mut **ws).await,
        Listen::Turns { .. } | Listen::Dictate { .. } | Listen::Browser => {
            std::future::pending().await
        }
    }
}
