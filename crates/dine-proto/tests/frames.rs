use dine_proto::frame::{self, FrameDecoder, FrameError, MAX_FRAME};
use dine_proto::term::{TermDecoder, TermFrame};
use dine_proto::{AgentInfo, AgentStatus, AttachHello, Request};

#[test]
fn json_frames_survive_arbitrary_chunking() {
    let a = Request::List;
    let b = Request::Attach {
        agent: "abc12345".parse().unwrap(),
    };
    let mut bytes = frame::encode(&a);
    bytes.extend(frame::encode(&b));

    for chunk in 1..bytes.len() {
        let mut d = FrameDecoder::default();
        let mut out: Vec<Request> = Vec::new();
        for piece in bytes.chunks(chunk) {
            d.push(piece);
            while let Some(m) = d.next_frame().unwrap() {
                out.push(m);
            }
        }
        assert_eq!(out, vec![a.clone(), b.clone()], "chunk size {chunk}");
    }
}

#[test]
fn oversized_frame_is_rejected_before_buffering_it() {
    let mut d = FrameDecoder::default();
    d.push(&((MAX_FRAME as u32) + 1).to_be_bytes());
    assert!(matches!(
        d.next_frame::<Request>(),
        Err(FrameError::TooLarge(_))
    ));
}

#[test]
fn garbage_json_is_an_error_not_a_panic() {
    let mut d = FrameDecoder::default();
    d.push(&3u32.to_be_bytes());
    d.push(b"{{{");
    assert!(matches!(
        d.next_frame::<Request>(),
        Err(FrameError::Json(_))
    ));
}

#[test]
fn terminal_frames_roundtrip_in_one_stream() {
    let frames = vec![
        TermFrame::Data(b"hello \x1b[31mred\x1b[0m".to_vec()),
        TermFrame::Resize {
            cols: 120,
            rows: 40,
        },
        TermFrame::Status(AgentStatus::NeedsInput),
        TermFrame::TurnEnd(AgentStatus::NeedsInput),
        TermFrame::Data(vec![]),
        TermFrame::Activity("Compiling worker ✓".into()),
        TermFrame::Kill,
        TermFrame::ScreenRequest,
        TermFrame::Screen("first\nsecond ✓".into()),
        TermFrame::Probe,
        TermFrame::Probed(dine_proto::health::Probe {
            quiet_ms: 61_000,
            pid: Some(42),
            exit: None,
            guest: Some("ab12".into()),
        }),
        TermFrame::At(dine_proto::Start {
            at: dine_proto::At {
                run: 1_798_000_000_000,
                bytes: 3 << 40,
            },
            modes: "\x1b[?1049h".into(),
        }),
        TermFrame::Exit(3),
    ];
    let bytes: Vec<u8> = frames.iter().flat_map(|f| f.encode()).collect();
    let mut d = TermDecoder::default();
    let mut out = Vec::new();
    for b in &bytes {
        d.push(std::slice::from_ref(b));
        while let Some(f) = d.next_frame().unwrap() {
            out.push(f);
        }
    }
    assert_eq!(out, frames);
}

#[test]
fn unknown_terminal_frame_type_is_an_error() {
    let mut d = TermDecoder::default();
    d.push(&[0xEE, 0, 0, 0, 0]);
    assert!(d.next_frame().is_err());
}

#[test]
fn an_activity_frame_that_is_not_utf8_is_malformed() {
    let mut d = TermDecoder::default();
    d.push(&[5, 0, 0, 0, 2, 0xff, 0xfe]);
    assert!(d.next_frame().is_err());
}

#[test]
fn peers_without_activity_still_interoperate() {
    let old: AgentInfo = serde_json::from_str(
        r#"{"id":"abc12345","harness":{"kind":"claude"},"prompt":null,"status":{"state":"idle"}}"#,
    )
    .unwrap();
    assert_eq!((old.activity, old.since), (None, None));
    let hello: AttachHello =
        serde_json::from_str(r#"{"interactive":false,"cols":0,"rows":0}"#).unwrap();
    assert!(!hello.activity);
}
