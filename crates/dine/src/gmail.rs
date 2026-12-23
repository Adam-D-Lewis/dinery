//! Sending one email through Gmail's API with an access token kept on the
//! host (`users.messages.send`), for an action its owner approved
//! (`daemon::approvals`). The message is built here from the fields the
//! owner saw, and only those: plain text, To, Cc and Subject, no other
//! header, so nothing hidden (a Bcc, an HTML part) goes out with it.

use dine_proto::approvals::Mail;

/// Gmail's API.
pub const API: &str = "https://gmail.googleapis.com";

/// What Gmail's API is: [`API`], or `DINE_GMAIL_API` (tests), set in
/// dined's own environment, which no sandbox reaches.
pub fn api() -> String {
    std::env::var("DINE_GMAIL_API").unwrap_or_else(|_| API.into())
}

/// The scopes that let a token send email.
pub const SEND_SCOPES: &[&str] = &[
    "https://www.googleapis.com/auth/gmail.send",
    "https://www.googleapis.com/auth/gmail.compose",
    "https://www.googleapis.com/auth/gmail.modify",
    "https://mail.google.com/",
];

/// `m` as an RFC 5322 message: its fields checked already
/// (`Action::checked`), the subject and body in UTF-8, base64 encoded, so
/// no line of theirs can become a header. Headers are folded: one address
/// a line, and the subject in encoded words of at most 75 characters
/// (RFC 2047), each holding whole characters.
pub fn message(m: &Mail) -> String {
    let b64 = |s: &str| data_encoding::BASE64.encode(s.as_bytes());
    let mut out = format!("To: {}\r\n", m.to.join(",\r\n "));
    if !m.cc.is_empty() {
        out.push_str(&format!("Cc: {}\r\n", m.cc.join(",\r\n ")));
    }
    let words: Vec<String> = pieces(&m.subject, 42)
        .iter()
        .map(|p| format!("=?UTF-8?B?{}?=", b64(p)))
        .collect();
    out.push_str(&format!("Subject: {}\r\n", words.join("\r\n ")));
    out.push_str("MIME-Version: 1.0\r\n");
    out.push_str("Content-Type: text/plain; charset=\"UTF-8\"\r\n");
    out.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
    let body = b64(&m.body);
    for line in body.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
        out.push_str("\r\n");
    }
    out
}

/// `s` cut into pieces of at most `max` bytes, never inside a character.
fn pieces(s: &str, max: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        let mut cut = rest.len().min(max);
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        out.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    out
}

#[derive(serde::Deserialize)]
struct Sent {
    id: String,
}

/// Sends `m` as the account of `token`. Returns the sent message's id.
/// Nothing secret is in an error.
pub async fn send(http: &reqwest::Client, token: &str, m: &Mail) -> anyhow::Result<String> {
    let url = format!(
        "{}/gmail/v1/users/me/messages/send",
        api().trim_end_matches('/')
    );
    let raw = data_encoding::BASE64URL_NOPAD.encode(message(m).as_bytes());
    let r = http
        .post(&url)
        .bearer_auth(token)
        .header("content-type", "application/json")
        .body(serde_json::json!({ "raw": raw }).to_string())
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Gmail could not be reached; it may not have been sent"))?;
    let status = r.status().as_u16();
    let bytes = crate::avatar::capped(r, 64 * 1024)
        .await
        .unwrap_or_default();
    if !(200..300).contains(&status) {
        anyhow::bail!(
            "Gmail refused it (HTTP {status}){}",
            match status {
                401 | 403 =>
                    ": the connection may not send email, or needs reconnecting in Settings > Connectors",
                _ => "",
            }
        );
    }
    let s: Sent = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("Gmail sent it but its answer was not the expected JSON"))?;
    Ok(s.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Header `name`'s value, unfolded (RFC 5322 2.2.3).
    fn header(msg: &str, name: &str) -> String {
        let head = msg.split("\r\n\r\n").next().unwrap();
        let unfolded = head.replace("\r\n ", " ");
        unfolded
            .split("\r\n")
            .find_map(|l| l.strip_prefix(&format!("{name}: ")))
            .unwrap_or_else(|| panic!("no {name} in {head}"))
            .to_owned()
    }

    #[test]
    fn long_headers_are_folded_and_read_back_whole() {
        let to: Vec<String> = (0..20)
            .map(|i| format!("{}{i}@mail.example.com", "a".repeat(40)))
            .collect();
        let subject = "Dinner plans for Friday, café at seven 👍 ".repeat(8);
        let m = Mail {
            to: to.clone(),
            cc: vec!["carol@example.com".into()],
            subject: subject.trim().to_owned(),
            body: "Hi".into(),
        };
        let msg = message(&m);
        for line in msg.split("\r\n") {
            assert!(line.len() <= 78, "a line over 78 characters: {line:?}");
        }
        assert_eq!(header(&msg, "To"), to.join(", "));
        assert_eq!(header(&msg, "Cc"), "carol@example.com");
        // Encoded words of at most 75 characters, each whole UTF-8.
        let words = header(&msg, "Subject");
        let mut back = Vec::new();
        for w in words.split(' ') {
            assert!(w.len() <= 75, "{w}");
            let b64 = w
                .strip_prefix("=?UTF-8?B?")
                .unwrap()
                .strip_suffix("?=")
                .unwrap();
            let bytes = data_encoding::BASE64.decode(b64.as_bytes()).unwrap();
            assert!(
                std::str::from_utf8(&bytes).is_ok(),
                "a word splits a character"
            );
            back.extend(bytes);
        }
        assert_eq!(String::from_utf8(back).unwrap(), m.subject);
    }
}
