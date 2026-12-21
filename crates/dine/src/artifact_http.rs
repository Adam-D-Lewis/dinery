//! A document's images over plain HTTP on the LAN-open port, so the app's
//! `<img>` can load them: `GET <prefix>/artifacts/<id>/<path>` for an image a
//! Markdown or HTML document brought, `GET <prefix>/artifacts/<id>` for an
//! image published on its own, `?machine=<id>` for one kept on another
//! machine. Each is read as the app reads it (`Request::ArtifactRead`), as
//! the person the sign-in proxy names, so who may see it is the document's
//! rule. Only images are served: a Markdown or HTML document itself never
//! becomes a page on the app's origin.
//!
//! Every answer carries `FILE_CSP` and `nosniff`, so an SVG opened on its
//! own runs no script, loads nothing but inline images and has an origin
//! of its own; inside the app's `<img>` it never runs script anyway.

use crate::daemon::Daemon;
use crate::lan_open::{header, spawn_stream, status, target};
use crate::wire::{read_frame, write_frame};
use dine_proto::artifacts::{FILE_CSP, Ref, image_media, local_ref};
use dine_proto::{Request, Response};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

/// Image requests served at once; more are answered 503, and never take
/// the app's WebSocket slots.
pub const MAX_AT_ONCE: usize = 16;

/// What a request for a document's image asks.
#[derive(Debug, PartialEq, Eq)]
pub struct Asked {
    id: String,
    /// A file of the document; None the document itself (an image).
    path: Option<String>,
    /// The path cannot name a file of the document (it leaves its folder,
    /// or is not a clean path): answered like a missing one.
    bad: bool,
}

/// The image a request head asks for: a GET, not a WebSocket upgrade, of a
/// path with `/artifacts/` in it. None for anything else.
pub fn asked(head: &[u8]) -> Option<Asked> {
    let line = head.split(|b| *b == b'\r').next()?;
    let line = std::str::from_utf8(line).ok()?;
    let mut words = line.split(' ');
    let (method, target) = (words.next()?, words.next()?);
    if method != "GET" || header(head, "upgrade").is_some() {
        return None;
    }
    let path = target.split(['?', '#']).next()?;
    let (_, rest) = path.split_once("/artifacts/")?;
    let (id, file) = match rest.split_once('/') {
        Some((id, file)) => (id, Some(file)),
        None => (rest, None),
    };
    let (path, bad) = match file.map(local_ref) {
        None => (None, false),
        Some(Ref::File(p)) => (Some(p), false),
        Some(Ref::Escapes | Ref::NotLocal) => (None, true),
    };
    Some(Asked {
        id: id.to_owned(),
        path,
        bad,
    })
}

/// Answers `asked` on `tcp`, a piece at a time as it is read.
pub async fn serve(
    d: Arc<Daemon>,
    head: &[u8],
    asked: Asked,
    mut tcp: TcpStream,
) -> anyhow::Result<()> {
    // Never for another site's page: it could not read the image, but it
    // could learn it is there, or show it as the person.
    if !fetched_by_the_app(head) {
        tcp.write_all(&status(403, "Forbidden")).await?;
        return Ok(());
    }
    let who = d.lan_principal(
        header(head, "x-auth-request-email").as_deref(),
        header(head, "x-auth-request-picture").as_deref(),
    );
    let route = target(head).and_then(|t| d.lan_route(t));
    let (Ok(who), Ok(route), false) = (who, route, asked.bad) else {
        tcp.write_all(&status(404, "Not Found")).await?;
        return Ok(());
    };
    let mut sent = 0u64;
    let mut version = None;
    loop {
        let req = Request::ArtifactRead {
            id: asked.id.clone(),
            path: asked.path.clone(),
            images: true,
            offset: sent,
            version: version.clone(),
        };
        let reply = ask(&d, who.clone(), route.clone(), req).await;
        let (data, size, media) = match reply {
            Ok(Response::ArtifactBytes {
                data,
                size,
                version: v,
                media,
            }) => {
                version = Some(v);
                (data, size, media)
            }
            // Nothing was sent yet: the same answer as a missing one.
            _ if sent == 0 => {
                tcp.write_all(&status(404, "Not Found")).await?;
                return Ok(());
            }
            _ => anyhow::bail!("the image stopped being readable half way"),
        };
        let data = data_encoding::BASE64.decode(data.as_bytes())?;
        if sent == 0 {
            // A Markdown or HTML document has no type here: it is not served.
            // Only the types dined itself names: a peer's word never reaches the head.
            let Some(media) = media.as_deref().and_then(served_media) else {
                tcp.write_all(&status(404, "Not Found")).await?;
                return Ok(());
            };
            send(&mut tcp, answer_head(media, size).as_bytes()).await?;
        }
        anyhow::ensure!(!data.is_empty() || sent == size, "the image ended early");
        send(&mut tcp, &data).await?;
        sent += data.len() as u64;
        if sent >= size {
            return Ok(tcp.shutdown().await?);
        }
    }
}

/// How long one write may wait for a reader, so a reader that stops
/// reading gives its slot back.
const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

async fn send(tcp: &mut TcpStream, bytes: &[u8]) -> anyhow::Result<()> {
    tokio::time::timeout(WRITE_TIMEOUT, tcp.write_all(bytes))
        .await
        .map_err(|_| anyhow::anyhow!("the reader stopped reading"))??;
    Ok(())
}

/// The content type to answer with: one of the image types dined names
/// (`image_media`), nothing else.
fn served_media(media: &str) -> Option<&'static str> {
    ["png", "jpg", "gif", "webp", "svg"]
        .into_iter()
        .filter_map(|ext| image_media(&format!("x.{ext}")))
        .find(|m| *m == media)
}

/// Whether the request is the app's own page's (or a direct visit), not
/// another site's: a browser says so in `Sec-Fetch-Site`. A head that
/// names it twice, or that `header` cannot read, is refused.
fn fetched_by_the_app(head: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(head) else {
        return false;
    };
    let named: Vec<&str> = text
        .split("\r\n")
        .skip(1)
        .filter_map(|l| l.split_once(':'))
        .filter(|(k, _)| k.trim().eq_ignore_ascii_case("sec-fetch-site"))
        .map(|(_, v)| v.trim())
        .collect();
    matches!(named.as_slice(), [] | ["same-origin"] | ["none"])
}

fn answer_head(media: &str, size: u64) -> String {
    format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: {media}\r\n\
         Content-Length: {size}\r\n\
         Content-Security-Policy: {FILE_CSP}\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\n\
         Referrer-Policy: no-referrer\r\n\
         Cache-Control: private, no-store\r\n\
         Connection: close\r\n\r\n"
    )
}

/// One request on a stream of its own, here or on the machine `route`
/// names, as `who`, and its reply.
async fn ask(
    d: &Arc<Daemon>,
    who: crate::authz::Principal,
    route: crate::gateway::Route,
    req: Request,
) -> anyhow::Result<Response> {
    let (mut ours, theirs) = tokio::io::duplex(64 * 1024);
    spawn_stream(d.clone(), Ok(who), Ok(route), theirs);
    write_frame(&mut ours, &req).await?;
    read_frame(&mut ours).await
}

#[cfg(test)]
mod tests {
    use super::{Asked, asked};

    fn get(target: &str) -> Option<Asked> {
        asked(format!("GET {target} HTTP/1.1\r\nHost: dine\r\n\r\n").as_bytes())
    }

    #[test]
    fn only_dineds_own_image_types_reach_an_answer() {
        assert_eq!(super::served_media("image/svg+xml"), Some("image/svg+xml"));
        for m in [
            "image/png\r\nSet-Cookie: x=1",
            "text/html",
            "image/x-icon",
            "",
        ] {
            assert_eq!(super::served_media(m), None, "{m:?}");
        }
    }

    #[test]
    fn another_sites_request_or_a_doubled_header_is_not_the_apps() {
        let head = |h: &str| format!("GET /a HTTP/1.1\r\nHost: dine\r\n{h}\r\n").into_bytes();
        assert!(super::fetched_by_the_app(&head("")));
        assert!(super::fetched_by_the_app(&head(
            "Sec-Fetch-Site: same-origin\r\n"
        )));
        assert!(super::fetched_by_the_app(&head("sec-fetch-site: none\r\n")));
        for h in [
            "Sec-Fetch-Site: cross-site\r\n",
            "Sec-Fetch-Site: same-site\r\n",
            "Sec-Fetch-Site: same-origin\r\nSec-Fetch-Site: cross-site\r\n",
        ] {
            assert!(!super::fetched_by_the_app(&head(h)), "{h:?}");
        }
        assert!(!super::fetched_by_the_app(
            b"GET /a HTTP/1.1\r\nX: \xff\r\n\r\n"
        ));
    }

    #[test]
    fn only_a_plain_get_of_an_artifacts_path_asks_for_an_image() {
        let file = |id: &str, path: Option<&str>, bad| Asked {
            id: id.into(),
            path: path.map(str::to_owned),
            bad,
        };
        assert_eq!(
            get("/ws/artifacts/0123456789abcdef/img/a%20b.svg?machine=x"),
            Some(file("0123456789abcdef", Some("img/a b.svg"), false))
        );
        assert_eq!(
            get("/artifacts/0123456789abcdef"),
            Some(file("0123456789abcdef", None, false))
        );
        assert_eq!(
            get("/ws/artifacts/0123456789abcdef/../x.png"),
            Some(file("0123456789abcdef", None, true))
        );
        assert_eq!(
            get("/ws/artifacts/0123456789abcdef/a%2fb.png"),
            Some(file("0123456789abcdef", None, true))
        );
        assert_eq!(get("/ws"), None);
        let upgrade = b"GET /ws/artifacts/0123456789abcdef HTTP/1.1\r\nUpgrade: websocket\r\n\r\n";
        assert_eq!(asked(upgrade), None);
        assert_eq!(
            asked(b"POST /ws/artifacts/0123456789abcdef HTTP/1.1\r\n\r\n"),
            None
        );
    }
}
