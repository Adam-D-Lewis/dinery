//! Documents agents publish for their owner with `dine artifact publish`:
//! a report, a summary, a page. Each is kept on the machine of the sandbox
//! that published it, after that sandbox is deleted, until someone deletes
//! it in the app.

use crate::{AgentId, WorkspaceId};
use serde::{Deserialize, Serialize};

/// The most bytes of a document one request or reply carries, so a piece
/// fits in a frame once base64 encoded. A document travels in as many as it
/// takes: its size is not bound to a frame's.
pub const CHUNK: usize = 2 << 20;
/// The most bytes one sandbox's documents may take on its machine's disk,
/// uploads still under way included, so one sandbox cannot fill it.
pub const QUOTA_PER_SANDBOX: u64 = 4 << 30;
/// The largest document the app's older `ArtifactGet` takes whole.
pub const MAX_WHOLE: usize = 2 << 20;
/// The longest title, in characters.
pub const MAX_TITLE: usize = 200;
/// The most documents one sandbox may keep.
pub const MAX_PER_SANDBOX: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    Markdown,
    Html,
    /// A picture on its own: PNG, JPEG, GIF, WebP or SVG.
    Image,
    /// A PDF: it can carry script, so it is only ever handed over whole to
    /// be saved, never shown inside the app.
    Pdf,
}

/// The most files (images) one document may bring along.
pub const MAX_FILES: usize = 500;

/// The policy every file of a document is served with, so even an SVG
/// opened on its own runs nothing, loads nothing but inline images, and
/// gets an origin of its own.
pub const FILE_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; sandbox";

/// An image that came with a document: its path relative to the
/// document's folder, as the document names it (`local_ref`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub path: String,
    pub size: u64,
    /// Its content type, checked against its first bytes when it was kept.
    pub media: String,
}

/// A file the sandbox says it sends after the document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDecl {
    pub path: String,
    pub size: u64,
}

/// The content type of an image named `name`, by its extension.
pub fn image_media(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        _ => return None,
    })
}

/// Whether `head`, a file's first bytes (4 KiB is enough), is an image (or
/// a PDF) of type `media`.
pub fn looks_like(media: &str, head: &[u8]) -> bool {
    match media {
        "image/png" => head.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => head.starts_with(&[0xff, 0xd8, 0xff]),
        "image/gif" => head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a"),
        "image/webp" => head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WEBP",
        "image/svg+xml" => String::from_utf8_lossy(&head[..head.len().min(4096)]).contains("<svg"),
        "application/pdf" => head.starts_with(b"%PDF-"),
        _ => false,
    }
}

/// The run of a workflow or schedule the publishing sandbox was started for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRef {
    /// The schedule's id, or `agents::run_key` of a workflow.
    pub schedule: String,
    pub run: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    /// 16 lowercase hex characters.
    pub id: String,
    pub title: String,
    pub format: Format,
    /// The document's size in bytes, as published, without its files.
    pub size: u64,
    pub created_ms: u64,
    pub workspace: WorkspaceId,
    /// The agent that published it.
    pub agent: Option<AgentId>,
    /// That agent's title when it published, kept for after its sandbox is gone.
    pub agent_title: String,
    /// Whose it is: the sandbox's owner. None: a sandbox started from a
    /// device, by no signed-in person.
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunRef>,
    /// A bare agent published it (`bare`): its content is untrusted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub untrusted: bool,
    /// An image's content type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<String>,
    /// The images a Markdown or HTML document refers to, kept with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<File>,
}

/// What a reference in a document (an image's address) names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ref {
    /// A file in the document's folder, as a clean relative path.
    File(String),
    /// A relative path that leaves the document's folder.
    Escapes,
    /// Not a local file: an address with a scheme, an absolute path, or
    /// something that cannot name a file (`web/src/artifact-ref-cases.json`).
    NotLocal,
}

/// The file a document's reference `raw` names relative to the document's
/// folder. The sandbox bundles by it, dined and the app look files up by
/// it, so all three read a reference alike.
pub fn local_ref(raw: &str) -> Ref {
    let raw = raw.trim();
    let raw = raw.split(['?', '#']).next().unwrap_or_default();
    let has_scheme = raw.split_once(':').is_some_and(|(s, _)| {
        s.starts_with(|c: char| c.is_ascii_alphabetic())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
    });
    if raw.is_empty() || raw.starts_with('/') || raw.contains('\\') || has_scheme {
        return Ref::NotLocal;
    }
    let mut parts: Vec<String> = Vec::new();
    for seg in raw.split('/') {
        let Some(seg) = percent_decoded(seg) else {
            return Ref::NotLocal;
        };
        if seg.contains('/') || seg.contains('\\') || seg.chars().any(char::is_control) {
            return Ref::NotLocal;
        }
        match seg.as_str() {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Ref::Escapes;
                }
            }
            _ => parts.push(seg),
        }
    }
    match parts.is_empty() {
        true => Ref::NotLocal,
        false => Ref::File(parts.join("/")),
    }
}

/// `%XX` escapes decoded; None for a broken escape or bytes that are not UTF-8.
fn percent_decoded(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}
