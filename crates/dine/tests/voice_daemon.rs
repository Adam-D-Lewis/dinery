//! Voice through a real dined and stand-ins for the owner's own speech
//! servers: an OpenAI-compatible transcriptions server, Pocket TTS's
//! `/tts`, and a realtime transcription WebSocket. dined finds the owner's
//! turns in the microphone's audio, asks for the words, speaks each
//! sentence in the chosen voice as it streams, stops at once on Hush, and
//! refuses any server off the owner's own network. Prints how long dine's
//! own layer adds to each step.

use crate::common;
use common::Dine;
use common::fake::World;
use dine_proto::voice::{
    Control, ListenApi, ListenEngine, SpeakApi, SpeakEngine, VoiceDecoder, VoiceEvent, VoiceFrame,
    VoicePrefs, VoiceSettings,
};
use dine_proto::{Request, Response};
use futures_core::Stream as _;
use futures_sink::Sink;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_websockets::{Message, ServerBuilder};

/// 80 ms of 16 kHz audio, in samples, as the app sends it.
const CHUNK: usize = 1280;

#[derive(Default)]
struct Heard {
    /// Each transcription request's body size and whether it held a WAV.
    transcribe: Vec<(usize, bool)>,
    /// Each transcription request's `temperature_inc` field ("": none).
    temperature_inc: Vec<String>,
    /// Each /tts request: its text and voice.
    tts: Vec<(String, String)>,
    /// Messages the realtime stand-in got.
    realtime: Vec<String>,
}

async fn read_head(tcp: &mut TcpStream) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut b = [0u8; 1];
        if tcp.read(&mut b).await.unwrap_or(0) == 0 {
            break;
        }
        head.push(b[0]);
    }
    String::from_utf8_lossy(&head).into_owned()
}

fn header(head: &str, name: &str) -> String {
    head.lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim().to_owned())
        })
        .unwrap_or_default()
}

/// A form field's value in a multipart body.
fn field(body: &str, name: &str) -> String {
    let key = format!("name=\"{name}\"\r\n\r\n");
    match body.find(&key) {
        Some(i) => body[i + key.len()..]
            .split("\r\n")
            .next()
            .unwrap_or("")
            .to_owned(),
        None => String::new(),
    }
}

/// A WAV header for a stream of unknown length, as Pocket TTS sends.
fn wav_head(rate: u32) -> Vec<u8> {
    let mut h = Vec::new();
    h.extend_from_slice(b"RIFF\xff\xff\xff\xffWAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&rate.to_le_bytes());
    h.extend_from_slice(&(rate * 2).to_le_bytes());
    h.extend_from_slice(&2u16.to_le_bytes());
    h.extend_from_slice(&16u16.to_le_bytes());
    h.extend_from_slice(b"data\xff\xff\xff\xff");
    h
}

/// One HTTP server: `/v1/audio/transcriptions` answers "run the tests";
/// `/tts` streams a WAV of `pieces` pieces of 0.1 s, `gap` apart. Each
/// connection answers one request and closes, and its answer says so
/// (`Connection: close`). Before, it said nothing, so dined's client kept
/// the connection for its next request and sent it onto a socket the
/// server had closed ("connection closed before message completed").
async fn fake_servers(heard: Arc<Mutex<Heard>>, pieces: usize, gap: Duration) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut tcp, _)) = l.accept().await {
            let heard = heard.clone();
            tokio::spawn(async move {
                let head = read_head(&mut tcp).await;
                let path = head.split(' ').nth(1).unwrap_or("").to_owned();
                let len: usize = header(&head, "content-length").parse().unwrap_or(0);
                let mut body = vec![0u8; len];
                tcp.read_exact(&mut body).await.unwrap();
                let text = String::from_utf8_lossy(&body).into_owned();
                if path == "/v1/audio/transcriptions" {
                    heard
                        .lock()
                        .unwrap()
                        .transcribe
                        .push((len, text.contains("RIFF")));
                    heard
                        .lock()
                        .unwrap()
                        .temperature_inc
                        .push(field(&text, "temperature_inc"));
                    let reply = r#"{"text":" run the tests "}"#;
                    let _ = tcp
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                                reply.len()
                            )
                            .as_bytes(),
                        )
                        .await;
                    return;
                }
                heard
                    .lock()
                    .unwrap()
                    .tts
                    .push((field(&text, "text"), field(&text, "voice_url")));
                let _ = tcp
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
                    .await;
                let mut first = wav_head(24_000);
                for i in 0..pieces {
                    let mut piece = std::mem::take(&mut first);
                    piece.extend(std::iter::repeat_n(7u8, 4800));
                    let mut out = format!("{:x}\r\n", piece.len()).into_bytes();
                    out.extend_from_slice(&piece);
                    out.extend_from_slice(b"\r\n");
                    if tcp.write_all(&out).await.is_err() {
                        return;
                    }
                    if i + 1 < pieces {
                        tokio::time::sleep(gap).await;
                    }
                }
                let _ = tcp.write_all(b"0\r\n\r\n").await;
            });
        }
    });
    url
}

/// A realtime transcription stand-in: once it has had 3 appends, a turn.
async fn fake_realtime(heard: Arc<Mutex<Heard>>) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((tcp, _)) = l.accept().await {
            let heard = heard.clone();
            tokio::spawn(async move {
                let (_, mut ws) = ServerBuilder::new().accept(tcp).await.unwrap();
                let mut appends = 0;
                while let Some(Ok(m)) = poll_fn(|cx| Pin::new(&mut ws).poll_next(cx)).await {
                    let Some(t) = m.as_text() else { continue };
                    heard.lock().unwrap().realtime.push(t.to_owned());
                    if t.contains("input_audio_buffer.append") {
                        appends += 1;
                        if appends == 3 {
                            for e in [
                                r#"{"type":"input_audio_buffer.speech_started"}"#,
                                r#"{"type":"conversation.item.input_audio_transcription.delta","delta":"run the"}"#,
                                r#"{"type":"conversation.item.input_audio_transcription.completed","transcript":"run the tests"}"#,
                            ] {
                                send(&mut ws, Message::text(e)).await;
                            }
                        }
                    }
                }
            });
        }
    });
    url
}

async fn send<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    ws: &mut tokio_websockets::WebSocketStream<S>,
    m: Message,
) {
    poll_fn(|cx| Pin::new(&mut *ws).poll_ready(cx))
        .await
        .unwrap();
    Pin::new(&mut *ws).start_send(m).unwrap();
    poll_fn(|cx| Pin::new(&mut *ws).poll_flush(cx))
        .await
        .unwrap();
}

/// A voice stream to dined, as the app holds it.
struct Voice {
    s: Box<dyn dine::client::Stream>,
    dec: VoiceDecoder,
}

impl Voice {
    async fn open(d: &Dine) -> Voice {
        Voice::opened(d, false).await
    }

    /// `dictate`: a stream for dictation.
    async fn opened(d: &Dine, dictate: bool) -> Voice {
        let mut c = d.client().await;
        c.raw(&Request::VoiceStream { dictate }).await.unwrap();
        Voice {
            s: c.into_stream(),
            dec: VoiceDecoder::default(),
        }
    }

    async fn put(&mut self, f: VoiceFrame) {
        self.s.write_all(&f.encode()).await.unwrap();
        self.s.flush().await.unwrap();
    }

    /// Microphone audio: `ms` of a tone loud enough to be speech, or of
    /// quiet room noise.
    async fn mic(&mut self, ms: usize, loud: bool) {
        let amp = if loud { 8000.0 } else { 30.0 };
        let bytes: Vec<u8> = (0..ms * 16)
            .flat_map(|i| (((i as f64 * 0.12).sin() * amp) as i16).to_le_bytes())
            .collect();
        for c in bytes.chunks(CHUNK * 2) {
            self.put(VoiceFrame::Mic(c.to_vec())).await;
        }
    }

    async fn next(&mut self) -> VoiceFrame {
        loop {
            if let Some(f) = self.dec.next_frame().unwrap() {
                return f;
            }
            let mut buf = [0u8; 16 * 1024];
            let n = tokio::time::timeout(Duration::from_secs(10), self.s.read(&mut buf))
                .await
                .expect("a frame within 10 s")
                .unwrap();
            assert!(n > 0, "the voice stream ended");
            self.dec.push(&buf[..n]);
        }
    }

    /// The next event, skipping speech audio.
    async fn event(&mut self) -> VoiceEvent {
        loop {
            if let VoiceFrame::Event(e) = self.next().await {
                return e;
            }
        }
    }
}

fn settings(machine: &str, listen: &str, speak: &str, api: ListenApi) -> VoiceSettings {
    VoiceSettings {
        machine: machine.into(),
        listen: Some(ListenEngine {
            api,
            url: format!("{listen}/v1"),
            model: "base.en".into(),
            language: Some("en".into()),
        }),
        speak: SpeakEngine {
            api: SpeakApi::PocketTts,
            url: speak.into(),
            model: String::new(),
            voice: "alba".into(),
        },
        end_of_turn_ms: Some(400),
    }
}

async fn set_up(d: &Dine, s: VoiceSettings) {
    let r = d.request(Request::VoiceSet { settings: Some(s) }).await;
    assert_eq!(r, Response::Ok, "{}", d.log());
}

#[tokio::test]
async fn dined_hears_the_owners_turns_and_speaks_each_sentence_in_the_chosen_voice() {
    let heard = Arc::new(Mutex::new(Heard::default()));
    let url = fake_servers(heard.clone(), 2, Duration::from_millis(20)).await;
    let w = World::start();
    let d = &w.d;
    let me = d.machine().await.id;

    // With nothing set up, the defaults: the browser hears and speaks.
    let Response::Voice { voice } = d.request(Request::VoiceGet).await else {
        panic!()
    };
    assert_eq!(voice.settings, Some(VoiceSettings::default()));
    // Turned off, a stream says where to turn it on.
    assert_eq!(
        d.request(Request::VoiceSet { settings: None }).await,
        Response::Ok
    );
    let mut c = d.client().await;
    let e = c
        .raw(&Request::VoiceStream { dictate: false })
        .await
        .err()
        .expect("refused")
        .to_string();
    assert!(e.contains("Settings > Connectors"), "{e}");
    // A server off the owner's network is refused.
    let r = d
        .request(Request::VoiceSet {
            settings: Some(settings(
                &me,
                "http://8.8.8.8",
                &url,
                ListenApi::Transcriptions,
            )),
        })
        .await;
    assert!(
        matches!(&r, Response::Error { message } if message.contains("own network")),
        "{r:?}"
    );

    set_up(d, settings(&me, &url, &url, ListenApi::Transcriptions)).await;
    let mut prefs = VoicePrefs::default();
    prefs.agents.insert("ab12cd34".into(), "javert".into());
    assert_eq!(
        d.request(Request::VoicePrefsSet {
            prefs: prefs.clone()
        })
        .await,
        Response::Ok
    );
    let Response::Voice { voice } = d.request(Request::VoiceGet).await else {
        panic!()
    };
    assert!(voice.editable);
    assert_eq!(voice.prefs, prefs);

    let mut v = Voice::open(d).await;
    v.mic(500, false).await;
    v.mic(1000, true).await;
    assert_eq!(v.event().await, VoiceEvent::Start);
    assert_eq!(
        v.event().await,
        VoiceEvent::Partial {
            text: "run the tests".into(),
            tail: String::new(),
        }
    );
    v.mic(320, false).await;
    // The last 80 ms of silence end the turn.
    let ended = Instant::now();
    v.mic(80, false).await;
    let turn = loop {
        match v.event().await {
            VoiceEvent::Partial { .. } => continue,
            e => break e,
        }
    };
    let turn_ms = ended.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(
        turn,
        VoiceEvent::Turn {
            text: "run the tests".into()
        }
    );
    let (_, wav) = *heard.lock().unwrap().transcribe.last().unwrap();
    assert!(wav, "the turn went as a WAV");

    let asked = Instant::now();
    v.put(VoiceFrame::Control(Control::Speak {
        id: 1,
        text: "Tests pass.".into(),
        voice: Some("javert".into()),
    }))
    .await;
    let mut audio = 0;
    let mut first_ms = None;
    loop {
        match v.next().await {
            VoiceFrame::Speech { id: 1, pcm } => {
                first_ms.get_or_insert(asked.elapsed().as_secs_f64() * 1000.0);
                audio += pcm.len();
            }
            VoiceFrame::Event(VoiceEvent::Spoken { id: 1 }) => break,
            VoiceFrame::Event(VoiceEvent::Partial { .. }) => {}
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(audio, 2 * 4800);
    // The reachability check opens a connection that asks nothing.
    let asked: Vec<_> = heard
        .lock()
        .unwrap()
        .tts
        .iter()
        .filter(|(t, _)| !t.is_empty())
        .cloned()
        .collect();
    assert_eq!(asked, [("Tests pass.".to_owned(), "javert".to_owned())]);
    println!(
        "dine's layer: the turn's words reached the app {turn_ms:.1} ms after its last silence; first speech audio {:.1} ms after the app asked",
        first_ms.unwrap()
    );
}

#[tokio::test]
async fn hush_stops_speech_at_once_and_drops_what_was_queued() {
    let heard = Arc::new(Mutex::new(Heard::default()));
    let url = fake_servers(heard.clone(), 50, Duration::from_millis(100)).await;
    let w = World::start();
    let d = &w.d;
    let me = d.machine().await.id;
    set_up(d, settings(&me, &url, &url, ListenApi::Transcriptions)).await;
    let mut v = Voice::open(d).await;
    for (id, text) in [(1, "A long answer."), (2, "Queued after it.")] {
        v.put(VoiceFrame::Control(Control::Speak {
            id,
            text: text.into(),
            voice: None,
        }))
        .await;
    }
    assert!(matches!(v.next().await, VoiceFrame::Speech { id: 1, .. }));
    let hushed = Instant::now();
    v.put(VoiceFrame::Control(Control::Hush)).await;
    let mut last = hushed;
    let deadline = Instant::now() + Duration::from_millis(800);
    while Instant::now() < deadline {
        let mut buf = [0u8; 16 * 1024];
        if let Ok(Ok(n)) =
            tokio::time::timeout(Duration::from_millis(100), v.s.read(&mut buf)).await
            && n > 0
        {
            v.dec.push(&buf[..n]);
            while let Some(f) = v.dec.next_frame().unwrap() {
                assert!(
                    !matches!(f, VoiceFrame::Speech { id: 2, .. }),
                    "the queued speech was dropped"
                );
                assert!(
                    !matches!(f, VoiceFrame::Event(VoiceEvent::Spoken { .. })),
                    "{f:?}"
                );
                last = Instant::now();
            }
        }
    }
    let stopped_ms = last.duration_since(hushed).as_secs_f64() * 1000.0;
    assert!(
        stopped_ms < 150.0,
        "speech went on {stopped_ms:.0} ms after Hush"
    );
    // Only requests that asked for something: a connection may open and close.
    let tts: Vec<_> = heard
        .lock()
        .unwrap()
        .tts
        .iter()
        .filter(|(t, _)| !t.is_empty())
        .cloned()
        .collect();
    assert_eq!(tts.len(), 1, "the queued sentence was never asked for");
    assert_eq!(tts[0].1, "alba", "the engine's default voice");
    println!("dine's layer: speech stopped {stopped_ms:.1} ms after Hush");
}

#[tokio::test]
async fn the_voice_picker_gets_pocket_tts_voices_previews_once_each_and_a_timed_check() {
    let heard = Arc::new(Mutex::new(Heard::default()));
    let url = fake_servers(heard.clone(), 3, Duration::from_millis(5)).await;
    let w = World::start();
    let d = &w.d;
    let me = d.machine().await.id;
    set_up(d, settings(&me, &url, &url, ListenApi::Transcriptions)).await;

    let Response::VoiceVoices { voices } = d.request(Request::VoiceVoices).await else {
        panic!()
    };
    let javert = voices
        .iter()
        .find(|v| v.id == "javert")
        .expect("a built-in voice");
    assert_eq!(javert.name, "Javert");
    assert!(
        voices
            .iter()
            .any(|v| v.id == "estelle" && v.note.as_deref() == Some("French"))
    );

    for _ in 0..2 {
        let r = d
            .request(Request::VoicePreview {
                voice: "marius".into(),
            })
            .await;
        let Response::VoicePreview { audio } = r else {
            panic!("{r:?}")
        };
        let pcm = data_encoding::BASE64.decode(audio.as_bytes()).unwrap();
        assert_eq!(pcm.len(), 3 * 4800);
    }
    let asked = heard
        .lock()
        .unwrap()
        .tts
        .iter()
        .filter(|(t, _)| !t.is_empty())
        .count();
    assert_eq!(asked, 1, "the second preview came from the cache");

    let r = d.request(Request::VoiceCheck).await;
    let Response::VoiceCheck { check } = r else {
        panic!("{r:?}")
    };
    assert_eq!(check.heard.as_deref(), Some("run the tests"));
    assert_eq!(check.audio_ms, 300);
    assert!(check.listen_ms.is_some());
    println!("check against the stand-ins: {check:?}");
}

#[tokio::test]
async fn finish_ends_the_turn_at_once_with_its_last_words_then_says_finished() {
    let heard = Arc::new(Mutex::new(Heard::default()));
    let url = fake_servers(heard.clone(), 1, Duration::ZERO).await;
    let w = World::start();
    let d = &w.d;
    let me = d.machine().await.id;
    set_up(d, settings(&me, &url, &url, ListenApi::Transcriptions)).await;
    let mut v = Voice::open(d).await;
    // Nothing said yet: finished at once.
    v.put(VoiceFrame::Control(Control::Finish)).await;
    assert_eq!(v.event().await, VoiceEvent::Finished);
    // Stopped mid-sentence, with no silence after it: the turn's words
    // still come, from all of its audio, before finished.
    v.mic(500, false).await;
    v.mic(1000, true).await;
    assert_eq!(v.event().await, VoiceEvent::Start);
    let before = heard.lock().unwrap().transcribe.len();
    v.put(VoiceFrame::Control(Control::Finish)).await;
    let turn = loop {
        match v.event().await {
            VoiceEvent::Partial { .. } => continue,
            e => break e,
        }
    };
    assert_eq!(
        turn,
        VoiceEvent::Turn {
            text: "run the tests".into()
        }
    );
    assert_eq!(v.event().await, VoiceEvent::Finished);
    let got = heard.lock().unwrap().transcribe.clone();
    assert!(got.len() > before, "the turn was transcribed");
    // The whole second of speech went (32 kB of 16 kHz audio and more).
    let (len, wav) = got.iter().max_by_key(|(l, _)| *l).copied().unwrap();
    assert!(wav && len > 32_000, "{len}");
}

#[tokio::test]
async fn dictation_shows_the_words_while_the_owner_speaks_through_pauses_and_stop_gives_the_whole_clips()
 {
    let heard = Arc::new(Mutex::new(Heard::default()));
    let url = fake_servers(heard.clone(), 1, Duration::ZERO).await;
    let w = World::start();
    let d = &w.d;
    let me = d.machine().await.id;
    set_up(d, settings(&me, &url, &url, ListenApi::Transcriptions)).await;
    let mut v = Voice::opened(d, true).await;
    v.mic(500, false).await;
    v.mic(1500, true).await;
    // The words show while the owner is still speaking.
    assert_eq!(
        v.event().await,
        VoiceEvent::Partial {
            text: "run the tests".into(),
            tail: "run the tests".into()
        }
    );
    // A pause longer than the end of a turn (400 ms) ends nothing.
    v.mic(1000, false).await;
    v.mic(1500, true).await;
    v.put(VoiceFrame::Control(Control::Finish)).await;
    let mut events = Vec::new();
    loop {
        match v.event().await {
            VoiceEvent::Finished => break,
            e => events.push(e),
        }
    }
    let (last, partials) = events.split_last().expect("words");
    assert_eq!(
        last,
        &VoiceEvent::Turn {
            text: "run the tests".into()
        },
        "{events:?}"
    );
    for e in partials {
        assert!(
            matches!(e, VoiceEvent::Partial { text, .. } if text == "run the tests"),
            "{e:?}"
        );
    }
    // Stop asked once for the whole clip: 4.5 s of 16 kHz audio, 144 kB.
    let got = heard.lock().unwrap().transcribe.clone();
    let (len, wav) = *got.last().unwrap();
    assert!(wav && len > 144_000, "{len}");
    assert!(got[..got.len() - 1].iter().all(|(l, _)| *l <= len));
    // Partials are asked with no retries at higher temperatures (whisper's
    // fallback took 3 s on audio ending in a pause, the words 0.2 s); the
    // final words keep them.
    let inc = heard.lock().unwrap().temperature_inc.clone();
    let (last_inc, partial_inc) = inc.split_last().unwrap();
    assert!(partial_inc.iter().all(|t| t == "0"), "{inc:?}");
    assert_eq!(last_inc, "");
}

#[tokio::test]
async fn a_realtime_server_decides_the_turns_itself() {
    let heard = Arc::new(Mutex::new(Heard::default()));
    let speak = fake_servers(heard.clone(), 1, Duration::ZERO).await;
    let rt = fake_realtime(heard.clone()).await;
    let w = World::start();
    let d = &w.d;
    let me = d.machine().await.id;
    let mut s = settings(&me, "", &speak, ListenApi::Realtime);
    s.listen.as_mut().unwrap().url = rt;
    set_up(d, s).await;
    let mut v = Voice::open(d).await;
    v.mic(240, true).await;
    assert_eq!(v.event().await, VoiceEvent::Start);
    assert_eq!(
        v.event().await,
        VoiceEvent::Partial {
            text: "run the".into(),
            tail: String::new(),
        }
    );
    assert_eq!(
        v.event().await,
        VoiceEvent::Turn {
            text: "run the tests".into()
        }
    );
    let got = heard.lock().unwrap().realtime.clone();
    assert!(
        got[0].contains("transcription_session.update")
            && got[0].contains("\"silence_duration_ms\":400"),
        "{}",
        got[0]
    );
    let append: serde_json::Value = serde_json::from_str(&got[1]).unwrap();
    let audio = append["audio"].as_str().unwrap();
    let bytes = data_encoding::BASE64.decode(audio.as_bytes()).unwrap();
    // 80 ms at 24 kHz, 16-bit.
    assert!((3830..=3840).contains(&bytes.len()), "{}", bytes.len());
}

#[tokio::test]
async fn with_the_browser_speaking_a_stream_opens_with_no_text_to_speech_server() {
    let w = World::start();
    let d = &w.d;
    // Nothing set up: the browser hears and speaks, so the stream opens
    // with no server anywhere.
    let mut v = Voice::open(d).await;
    v.put(VoiceFrame::Control(Control::Hush)).await;
    drop(v);
    let Response::VoiceVoices { voices } = d.request(Request::VoiceVoices).await else {
        panic!("{}", d.log())
    };
    assert!(voices.is_empty());
    let r = d.request(Request::VoiceCheck).await;
    assert!(
        matches!(&r, Response::Error { message } if message.contains("the browser speaks")),
        "{r:?}"
    );

    // A server hears; the browser still speaks.
    let heard = Arc::new(Mutex::new(Heard::default()));
    let url = fake_servers(heard.clone(), 1, Duration::from_millis(5)).await;
    let me = d.machine().await.id;
    let mut s = settings(&me, &url, "", ListenApi::Transcriptions);
    s.speak.api = SpeakApi::Browser;
    s.speak.voice = String::new();
    set_up(d, s).await;
    let mut v = Voice::open(d).await;
    v.mic(300, false).await;
    v.mic(1000, true).await;
    assert_eq!(v.event().await, VoiceEvent::Start);
    v.mic(480, false).await;
    let turn = loop {
        match v.event().await {
            VoiceEvent::Partial { .. } => continue,
            e => break e,
        }
    };
    assert_eq!(
        turn,
        VoiceEvent::Turn {
            text: "run the tests".into()
        }
    );
}

#[tokio::test]
async fn a_speech_server_this_machine_cannot_reach_is_named_in_plain_words_before_the_stream_opens()
{
    // A port nothing listens on.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let w = World::start();
    let d = &w.d;
    let m = d.machine().await;
    let mut s = settings(&m.id, "", &url, ListenApi::Transcriptions);
    s.listen = None;
    set_up(d, s).await;
    let mut c = d.client().await;
    let e = c
        .raw(&Request::VoiceStream { dictate: false })
        .await
        .err()
        .expect("refused")
        .to_string();
    // On this machine itself nothing to let through: none is set up.
    assert!(
        e.contains(&format!("{} has no text-to-speech server at {url}", m.name))
            && e.contains("scripts/speech/install.sh")
            && !e.contains("firewall"),
        "{e}"
    );
}

#[tokio::test]
async fn the_owner_sets_the_speech_server_from_the_command_line_and_keeps_the_rest() {
    let w = World::start();
    let d = &w.d;
    let saved = || async {
        let Response::Voice { voice } = d.request(Request::VoiceGet).await else {
            panic!("{}", d.log())
        };
        voice.settings
    };
    // A fleet that never saved voice settings speaks in the browser.
    let shown = d.cli(&["voice", "show"]);
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(shown.contains("Speaks: the browser"), "{shown}");

    let heard = settings(
        "",
        "http://10.0.0.30:8000",
        "http://127.0.0.1:8095",
        ListenApi::Transcriptions,
    );
    set_up(d, heard.clone()).await;
    d.cli(&[
        "voice",
        "speak",
        "--url",
        "http://10.0.0.20:8095",
        "--voice",
        "marius",
    ]);
    let s = saved().await.expect("voice on");
    assert_eq!(s.speak.url, "http://10.0.0.20:8095");
    assert_eq!(s.speak.voice, "marius");
    assert_eq!(s.speak.api, SpeakApi::PocketTts);
    // What hears, and everything else, stays as it was.
    assert_eq!(s.listen, heard.listen);
    assert_eq!(s.end_of_turn_ms, heard.end_of_turn_ms);

    d.cli(&[
        "voice",
        "speak",
        "--api",
        "speech",
        "--url",
        "http://10.0.0.20:8880/v1",
        "--model",
        "kokoro",
        "--voice",
        "af_heart",
    ]);
    let s = saved().await.unwrap();
    assert_eq!(
        (s.speak.api, s.speak.model.as_str()),
        (SpeakApi::Speech, "kokoro")
    );

    // A server off the owner's own network is refused, and nothing changes.
    let o = d.run(&["voice", "speak", "--url", "http://203.0.113.5:8095"], "");
    assert!(!o.status.success());
    assert_eq!(saved().await.unwrap().speak.url, "http://10.0.0.20:8880/v1");

    d.cli(&["voice", "off"]);
    assert_eq!(saved().await, None);
    // From off, speak turns voice on again with the defaults for the rest.
    d.cli(&["voice", "speak", "--url", "http://10.0.0.20:8095"]);
    let s = saved().await.unwrap();
    assert_eq!(s.listen, None);
    assert_eq!(s.speak.voice, dine_proto::voice::DEFAULT_VOICE);
}
