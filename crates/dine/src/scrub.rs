//! Masking secrets out of what a sandbox is sent: header values and
//! response bodies, chunk by chunk, keeping lengths. Used by the AWS proxy
//! (the real keys), the API guard (its tokens, and every key-shaped value)
//! and the cookie proxy (a profile's cookie values).

use hyper::body::{Body, Bytes, Frame, Incoming};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

/// Overwrites every copy of a secret in `b` with `*`, keeping its length
/// (so Content-Length still holds). Whether it found one.
pub fn mask(b: &mut [u8], secrets: &[Vec<u8>]) -> bool {
    let mut found = false;
    for s in secrets {
        let mut i = 0;
        while i + s.len() <= b.len() {
            if b[i..i + s.len()] == s[..] {
                b[i..i + s.len()].fill(b'*');
                found = true;
                i += s.len();
            } else {
                i += 1;
            }
        }
    }
    found
}

/// A response body with secrets masked out, that ends with an error
/// when its grant is revoked, so the sandbox's connection closes
/// mid-stream. It holds back the last few bytes of each chunk in case a
/// secret runs across into the next.
pub struct Scrub {
    inner: Incoming,
    secrets: Arc<Vec<Vec<u8>>>,
    keep: usize,
    held: Vec<u8>,
    trailers: Option<Frame<Bytes>>,
    done: bool,
    cut: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
    /// The error the body ends with when `cut` fires.
    why: &'static str,
}

impl Scrub {
    /// `inner` with every copy of `secrets` masked; `keep` bytes are held
    /// back between chunks (the longest secret's length less one).
    pub fn new(
        inner: Incoming,
        secrets: Arc<Vec<Vec<u8>>>,
        keep: usize,
        cut: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
        why: &'static str,
    ) -> Scrub {
        Scrub {
            inner,
            secrets,
            keep,
            held: Vec::new(),
            trailers: None,
            done: false,
            cut,
            why,
        }
    }
}

impl Body for Scrub {
    type Data = Bytes;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let why = self.why;
        if let Some(cut) = self.cut.as_mut()
            && cut.as_mut().poll(cx).is_ready()
        {
            return Poll::Ready(Some(Err(why.into())));
        }
        if let Some(t) = self.trailers.take() {
            return Poll::Ready(Some(Ok(t)));
        }
        if self.done {
            return Poll::Ready(None);
        }
        loop {
            match Pin::new(&mut self.inner).poll_frame(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Err(e))) => return Poll::Ready(Some(Err(Box::new(e)))),
                Poll::Ready(Some(Ok(f))) => match f.into_data() {
                    Ok(d) => {
                        let me = &mut *self;
                        me.held.extend_from_slice(&d);
                        mask(&mut me.held, &me.secrets);
                        let n = me.held.len().saturating_sub(me.keep);
                        if n > 0 {
                            let out: Vec<u8> = me.held.drain(..n).collect();
                            return Poll::Ready(Some(Ok(Frame::data(out.into()))));
                        }
                    }
                    Err(t) => {
                        let rest = std::mem::take(&mut self.held);
                        if rest.is_empty() {
                            return Poll::Ready(Some(Ok(t)));
                        }
                        self.trailers = Some(t);
                        return Poll::Ready(Some(Ok(Frame::data(rest.into()))));
                    }
                },
                Poll::Ready(None) => {
                    self.done = true;
                    let rest = std::mem::take(&mut self.held);
                    return Poll::Ready((!rest.is_empty()).then(|| Ok(Frame::data(rest.into()))));
                }
            }
        }
    }
}

/// Field names whose value is a credential, lower case: as JSON keys, XML
/// elements, environment variables or ini keys.
pub const CREDENTIAL_FIELDS: &[&str] = &[
    "secretaccesskey",
    "secret_access_key",
    "aws_secret_access_key",
    "sessiontoken",
    "session_token",
    "aws_session_token",
    "keymaterial",
    "privatekey",
    "private_key",
    "password",
    "secretstring",
];

/// Overwrites with `*`, keeping lengths, the value of every credential
/// field in `b` (JSON, JSON inside a JSON string, XML, `KEY=value`,
/// `key = value`) and the body of every PEM private key. Whether it found one.
pub fn mask_credentials(b: &mut [u8]) -> bool {
    mask_fields(b, &[CREDENTIAL_FIELDS])
}

/// More field names whose value is a key, a secret or a connection string
/// holding one, as Azure, Microsoft Graph and Cloudflare name them.
pub const API_KEY_FIELDS: &[&str] = &[
    "accountkey",
    "sharedaccesskey",
    "sharedaccesssignature",
    "primarykey",
    "secondarykey",
    "primarymasterkey",
    "secondarymasterkey",
    "primaryreadonlymasterkey",
    "secondaryreadonlymasterkey",
    "primaryconnectionstring",
    "secondaryconnectionstring",
    "connectionstring",
    "clientsecret",
    "client_secret",
    "secrettext",
    "sig",
    "token",
    "accesstoken",
    "access_token",
    "refreshtoken",
    "refresh_token",
];

/// `mask_credentials`, and also the values of `API_KEY_FIELDS` and every
/// quoted value shaped like a key whatever it is named: base64 of 32 or 64
/// bytes (Azure's account, Service Bus and Cosmos DB keys) and Microsoft
/// Entra client secrets. Whether it found one.
pub fn mask_api_keys(b: &mut [u8]) -> bool {
    mask_fields(b, &[CREDENTIAL_FIELDS, API_KEY_FIELDS]) | mask_key_shapes(b)
}

/// Overwrites every `"..."` whose contents look like a key.
fn mask_key_shapes(b: &mut [u8]) -> bool {
    let b64 = |c: &u8| c.is_ascii_alphanumeric() || *c == b'+' || *c == b'/';
    let key = |v: &[u8]| match v.len() {
        44 => v[..43].iter().all(b64) && v[43] == b'=',
        88 => v[..86].iter().all(b64) && v.ends_with(b"=="),
        // Entra client secrets: three characters, a digit, `Q~`, the rest.
        34..=48 => {
            v[3].is_ascii_digit()
                && v[4] == b'Q'
                && v[5] == b'~'
                && v.iter()
                    .all(|c| c.is_ascii_alphanumeric() || b"_~.-".contains(c))
        }
        _ => false,
    };
    let mut found = false;
    let mut i = 0;
    while let Some(open) = b[i..].iter().position(|&c| c == b'"').map(|j| i + j) {
        let Some(close) = b[open + 1..]
            .iter()
            .position(|&c| c == b'"')
            .map(|j| open + 1 + j)
        else {
            break;
        };
        if key(&b[open + 1..close]) {
            b[open + 1..close].fill(b'*');
            found = true;
        }
        i = close + 1;
    }
    found
}

/// Masks the value of every field named in `fields`, and the body of every
/// PEM private key.
fn mask_fields(b: &mut [u8], fields: &[&[&str]]) -> bool {
    let lower = b.to_ascii_lowercase();
    let mut found = false;
    for f in fields.iter().flat_map(|f| f.iter()) {
        let mut from = 0;
        while let Some(i) = find(&lower[from..], f.as_bytes()).map(|i| i + from) {
            from = i + f.len();
            let before = i.checked_sub(1).map(|j| lower[j]);
            // Part of a longer name (`mysessiontoken`), unless that is an
            // escape inside a JSON string: `\nAWS_SECRET_ACCESS_KEY=`.
            let escaped =
                i >= 2 && lower[i - 2] == b'\\' && matches!(before, Some(b'n' | b'r' | b't'));
            if !escaped && before.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_') {
                continue;
            }
            if let Some((start, end)) = value_after(&lower, before, from) {
                b[start..end].fill(b'*');
                found |= end > start;
            }
        }
    }
    // PEM private keys: the base64 between the markers.
    let mut from = 0;
    while let Some(i) = find(&lower[from..], b"-----begin ").map(|i| i + from) {
        let Some(head_end) = find(&lower[i + 11..], b"-----").map(|j| i + 11 + j + 5) else {
            break;
        };
        from = head_end;
        if !lower[i..head_end].ends_with(b"private key-----") {
            continue;
        }
        let Some(end) = find(&lower[head_end..], b"-----end").map(|j| head_end + j) else {
            break;
        };
        b[head_end..end]
            .iter_mut()
            .zip(&lower[head_end..end])
            .for_each(|(c, l)| {
                if l.is_ascii_alphanumeric() || *l == b'+' || *l == b'/' || *l == b'=' {
                    *c = b'*';
                }
            });
        found |= end > head_end;
        from = end;
    }
    found
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Where the value of a field whose name ends at `at` is, if a value
/// follows it.
fn value_after(b: &[u8], before: Option<u8>, mut at: usize) -> Option<(usize, usize)> {
    let get = |i: usize| b.get(i).copied();
    // <Field>value</Field>
    if before == Some(b'<') && get(at) == Some(b'>') {
        let start = at + 1;
        let end = start + b[start..].iter().position(|&c| c == b'<')?;
        return Some((start, end));
    }
    // The key's closing quote: `"` or, inside a JSON string, `\"`.
    if get(at) == Some(b'\\') && get(at + 1) == Some(b'"') {
        at += 2;
    } else if matches!(get(at), Some(b'"' | b'\'')) {
        at += 1;
    }
    while matches!(get(at), Some(b' ' | b'\t')) {
        at += 1;
    }
    if !matches!(get(at), Some(b':' | b'=')) {
        return None;
    }
    at += 1;
    while matches!(get(at), Some(b' ' | b'\t')) {
        at += 1;
    }
    // The value: quoted (`"..."`, `\"...\"`, `'...'`) or bare.
    let (start, end) = if get(at) == Some(b'\\') && get(at + 1) == Some(b'"') {
        let start = at + 2;
        let end = start + find(&b[start..], b"\\\"")?;
        (start, end)
    } else if get(at) == Some(b'"') {
        let start = at + 1;
        let mut end = start;
        while end < b.len() && !(b[end] == b'"' && b[end - 1] != b'\\') {
            end += 1;
        }
        (start, end)
    } else if get(at) == Some(b'\'') {
        let start = at + 1;
        (start, start + b[start..].iter().position(|&c| c == b'\'')?)
    } else {
        let start = at;
        let mut end = start;
        while end < b.len()
            && !matches!(
                b[end],
                b' ' | b'\t' | b'\r' | b'\n' | b',' | b';' | b'}' | b'"' | b'&' | b'<'
            )
            && !(b[end] == b'\\' && matches!(b.get(end + 1), Some(b'n' | b'"' | b'r' | b't')))
        {
            end += 1;
        }
        (start, end)
    };
    // `null`, `true`, numbers: not a credential.
    let v = &b[start..end];
    (v.len() >= 6 && v != b"null").then_some((start, end))
}
