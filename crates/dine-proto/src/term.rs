//! Terminal stream frames: `[type u8][len u32 big-endian][payload]`.

use crate::frame::{FrameError, MAX_FRAME, peek_len};
use crate::{AgentStatus, AttachHello};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermFrame {
    /// First frame a client sends on an attach stream.
    Hello(AttachHello),
    Data(Vec<u8>),
    Resize {
        cols: u16,
        rows: u16,
    },
    Status(AgentStatus),
    Exit(i32),
    /// The screen's last line of text changed; only to watchers that ask.
    Activity(String),
    /// Ends the program and everything in its process group. The session
    /// answers with `Exit` as usual.
    Kill,
    /// Asks the session for the text of its screen; it answers with `Screen`.
    ScreenRequest,
    /// Everything the program printed, as plain text, one `\n` between lines.
    Screen(String),
    /// Ends a session whose program has exited: its server stops and its id
    /// is free for a new program. Ignored while the program runs.
    End,
    /// Asks the session how it is; it answers with `Probed`.
    Probe,
    Probed(crate::health::Probe),
    /// How the agent's turn ended (done, or waiting for the person), from
    /// a hook of an agent whose output alone shows it working.
    TurnEnd(AgentStatus),
    /// To a client that asked (`AttachHello::proofs`), before its first
    /// status: this session tells which prompts its program submitted, and
    /// at which level (`PROOFS_LEVEL`): what else it understands. A
    /// session that sent it with no payload is level 0.
    Proofs(u32),
    /// From a typist, before what it types: its attempt's id. Every prompt
    /// the program submits from then on is told with it (`Took`). Sent only
    /// to a session that said `Proofs`; an older one ends the connection.
    Expect(String),
    /// From a hook: the program submitted a prompt. A payload that is a
    /// bare `prompt_hash` came from a hook of level 0, which names no
    /// source.
    Submitted(crate::Submitted),
    /// To watchers that asked: a prompt the program submitted, with the
    /// attempts typed in before it. Each is told again to every such
    /// watcher that attaches later.
    Took(crate::Took),
    /// From dined, to a session that said `Proofs`: its agent's hooks say
    /// when it works, so its output alone never says working (a program
    /// started again draws itself before any hook, which is no turn). The
    /// session answers with its `Status`, once the frame has taken effect.
    /// dined launches such a session with `HOOKS_ONLY_ENV` instead, so it
    /// holds from the program's first output; the frame is for a session
    /// launched before that.
    HooksOnly,
    /// From dined, to a session that said `Proofs`: its program records
    /// each prompt it takes in a file of this kind (`"aider-chat"`), which
    /// the session reads as a prompt hook's report, from then on.
    PromptLog(String),
    /// To a viewer that asked (`AttachHello::from`): where the output from
    /// here on starts. First on its stream, and again when it was too far
    /// behind to be sent all of it.
    At(crate::Start),
}

const HELLO: u8 = 0;
const DATA: u8 = 1;
const RESIZE: u8 = 2;
const STATUS: u8 = 3;
const EXIT: u8 = 4;
const ACTIVITY: u8 = 5;
const KILL: u8 = 6;
const SCREEN_REQUEST: u8 = 7;
const SCREEN: u8 = 8;
const END: u8 = 9;
const PROBE: u8 = 10;
const PROBED: u8 = 11;
const TURN_END: u8 = 12;
const PROOFS: u8 = 13;
const EXPECT: u8 = 14;
const SUBMITTED: u8 = 15;
const TOOK: u8 = 16;
const HOOKS_ONLY: u8 = 17;
const PROMPT_LOG: u8 = 18;
const AT: u8 = 19;

/// Set in a session server's environment when dined launches it for an
/// agent whose hooks say when it works: hooks-only (`HooksOnly`) from its
/// start, before its program prints anything. A dine-guest from before it
/// ignores it.
pub const HOOKS_ONLY_ENV: &str = "DINE_HOOKS_ONLY";

/// What a session of this build understands besides `Proofs` itself:
/// 1 adds `HooksOnly`, `PromptLog`, and `Submitted` naming its source.
pub const PROOFS_LEVEL: u32 = 1;

impl TermFrame {
    pub fn encode(&self) -> Vec<u8> {
        let (kind, payload) = match self {
            TermFrame::Hello(h) => (HELLO, serde_json::to_vec(h).expect("serializes")),
            TermFrame::Data(d) => (DATA, d.clone()),
            TermFrame::Resize { cols, rows } => {
                (RESIZE, [cols.to_be_bytes(), rows.to_be_bytes()].concat())
            }
            TermFrame::Status(s) => (STATUS, serde_json::to_vec(s).expect("serializes")),
            TermFrame::Exit(code) => (EXIT, code.to_be_bytes().to_vec()),
            TermFrame::Activity(line) => (ACTIVITY, line.as_bytes().to_vec()),
            TermFrame::Kill => (KILL, Vec::new()),
            TermFrame::ScreenRequest => (SCREEN_REQUEST, Vec::new()),
            TermFrame::Screen(text) => (SCREEN, text.as_bytes().to_vec()),
            TermFrame::End => (END, Vec::new()),
            TermFrame::Probe => (PROBE, Vec::new()),
            TermFrame::Probed(p) => (PROBED, serde_json::to_vec(p).expect("serializes")),
            TermFrame::TurnEnd(s) => (TURN_END, serde_json::to_vec(s).expect("serializes")),
            TermFrame::Proofs(level) => (PROOFS, level.to_be_bytes().to_vec()),
            TermFrame::Expect(id) => (EXPECT, id.as_bytes().to_vec()),
            TermFrame::Submitted(s) => (SUBMITTED, serde_json::to_vec(s).expect("serializes")),
            TermFrame::Took(t) => (TOOK, serde_json::to_vec(t).expect("serializes")),
            TermFrame::HooksOnly => (HOOKS_ONLY, Vec::new()),
            TermFrame::PromptLog(kind) => (PROMPT_LOG, kind.as_bytes().to_vec()),
            TermFrame::At(a) => (AT, serde_json::to_vec(a).expect("serializes")),
        };
        debug_assert!(payload.len() <= MAX_FRAME);
        let mut out = Vec::with_capacity(5 + payload.len());
        out.push(kind);
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(&payload);
        out
    }

    /// Splits terminal output into data frames no larger than `MAX_FRAME`.
    pub fn data_frames(bytes: &[u8]) -> impl Iterator<Item = TermFrame> + '_ {
        bytes.chunks(64 * 1024).map(|c| TermFrame::Data(c.to_vec()))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TermError {
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("unknown terminal frame type {0}")]
    UnknownType(u8),
    #[error("malformed {0} frame")]
    Malformed(&'static str),
}

#[derive(Default)]
pub struct TermDecoder {
    buf: Vec<u8>,
}

impl TermDecoder {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn next_frame(&mut self) -> Result<Option<TermFrame>, TermError> {
        let Some(&kind) = self.buf.first() else {
            return Ok(None);
        };
        if !matches!(kind, HELLO..=AT) {
            return Err(TermError::UnknownType(kind));
        }
        let Some(len) = peek_len(&self.buf[1..])? else {
            return Ok(None);
        };
        if self.buf.len() < 5 + len {
            return Ok(None);
        }
        let p = &self.buf[5..5 + len];
        let frame = match kind {
            HELLO => TermFrame::Hello(serde_json::from_slice(p).map_err(FrameError::from)?),
            DATA => TermFrame::Data(p.to_vec()),
            RESIZE => match p {
                [a, b, c, d] => TermFrame::Resize {
                    cols: u16::from_be_bytes([*a, *b]),
                    rows: u16::from_be_bytes([*c, *d]),
                },
                _ => return Err(TermError::Malformed("resize")),
            },
            STATUS => TermFrame::Status(serde_json::from_slice(p).map_err(FrameError::from)?),
            EXIT => match p {
                [a, b, c, d] => TermFrame::Exit(i32::from_be_bytes([*a, *b, *c, *d])),
                _ => return Err(TermError::Malformed("exit")),
            },
            ACTIVITY => TermFrame::Activity(
                String::from_utf8(p.to_vec()).map_err(|_| TermError::Malformed("activity"))?,
            ),
            KILL => TermFrame::Kill,
            SCREEN_REQUEST => TermFrame::ScreenRequest,
            SCREEN => TermFrame::Screen(
                String::from_utf8(p.to_vec()).map_err(|_| TermError::Malformed("screen"))?,
            ),
            END => TermFrame::End,
            PROBE => TermFrame::Probe,
            PROBED => TermFrame::Probed(serde_json::from_slice(p).map_err(FrameError::from)?),
            TURN_END => TermFrame::TurnEnd(serde_json::from_slice(p).map_err(FrameError::from)?),
            PROOFS => TermFrame::Proofs(match p {
                [a, b, c, d] => u32::from_be_bytes([*a, *b, *c, *d]),
                _ => 0,
            }),
            EXPECT => TermFrame::Expect(
                String::from_utf8(p.to_vec()).map_err(|_| TermError::Malformed("expect"))?,
            ),
            SUBMITTED => TermFrame::Submitted(match serde_json::from_slice(p) {
                Ok(s) => s,
                Err(_) => crate::Submitted {
                    hash: String::from_utf8(p.to_vec())
                        .map_err(|_| TermError::Malformed("submitted"))?,
                    by: None,
                },
            }),
            TOOK => TermFrame::Took(serde_json::from_slice(p).map_err(FrameError::from)?),
            HOOKS_ONLY => TermFrame::HooksOnly,
            PROMPT_LOG => TermFrame::PromptLog(
                String::from_utf8(p.to_vec()).map_err(|_| TermError::Malformed("prompt log"))?,
            ),
            AT => TermFrame::At(serde_json::from_slice(p).map_err(FrameError::from)?),
            _ => unreachable!("checked above"),
        };
        self.buf.drain(..5 + len);
        Ok(Some(frame))
    }
}
