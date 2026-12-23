//! Slack's Web API, for a token connected as a Slack connection: whose it
//! is (`auth.test`), and posting one message its owner approved
//! (`chat.postMessage`, `daemon::approvals`) as plain text, exactly as
//! shown: no markup, no link or file previews, no names turned into
//! mentions.

use dine_proto::approvals::SlackMessage;

/// Slack's address: [`BASE`], or `DINE_SLACK_API` (tests), set in dined's
/// own environment, which no sandbox reaches.
pub const BASE: &str = "https://slack.com";

pub fn base() -> String {
    crate::connect::api_base("DINE_SLACK_API", BASE)
}

#[derive(serde::Deserialize)]
struct Answer {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    team: Option<String>,
    #[serde(default)]
    team_id: Option<String>,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    ts: Option<String>,
}

/// One call of method `method` with `token`: a GET, or a POST of `body`.
async fn call(
    http: &reqwest::Client,
    token: &str,
    method: &str,
    body: Option<serde_json::Value>,
) -> anyhow::Result<Answer> {
    let url = format!("{}/api/{method}", base().trim_end_matches('/'));
    let req = match body {
        None => http.get(&url),
        Some(b) => http
            .post(&url)
            .header("content-type", "application/json; charset=utf-8")
            .body(b.to_string()),
    };
    let r = req
        .bearer_auth(token)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Slack could not be reached"))?;
    let status = r.status().as_u16();
    let bytes = crate::avatar::capped(r, 64 * 1024)
        .await
        .ok_or_else(|| anyhow::anyhow!("Slack's answer was cut off"))?;
    let a: Answer = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("Slack answered HTTP {status}, not the expected JSON"))?;
    if !a.ok {
        let why: String = a
            .error
            .unwrap_or_default()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .take(80)
            .collect();
        anyhow::bail!("Slack refused it ({why})");
    }
    Ok(a)
}

/// Whose `token` is, as Slack says: its workspace's id, and "Workspace ·
/// user" in words. Nothing secret is in an error.
pub async fn whose(http: &reqwest::Client, token: &str) -> anyhow::Result<(String, String)> {
    let a = call(http, token, "auth.test", None)
        .await
        .map_err(|e| anyhow::anyhow!("{e:#}: the token may be revoked or mistyped"))?;
    let clean = |s: Option<String>| {
        s.unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control())
            .take(60)
            .collect::<String>()
    };
    let team = clean(a.team);
    let user = clean(a.user);
    Ok((clean(a.team_id), format!("{team} · {user}")))
}

/// `text` as Slack shows it as written: `&`, `<` and `>` escaped, which
/// Slack reads as links, mentions (`<!channel>`, `<@U0123>`) and entities
/// even with markup off.
pub fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Posts `m` with `token`, once Slack says it is still a token of
/// workspace `team` (the one the owner saw). Returns the channel and the
/// message's time stamp, Slack's id for it.
pub async fn post(
    http: &reqwest::Client,
    token: &str,
    team: &str,
    m: &SlackMessage,
) -> anyhow::Result<String> {
    let (now, _) = whose(http, token).await?;
    if now != team {
        anyhow::bail!("the Slack token is now another workspace's; nothing was posted");
    }
    let body = serde_json::json!({
        "channel": m.channel,
        "text": escaped(&m.text),
        "mrkdwn": false,
        "parse": "none",
        "link_names": false,
        "unfurl_links": false,
        "unfurl_media": false,
    });
    let a = call(http, token, "chat.postMessage", Some(body)).await?;
    Ok(format!(
        "{} {}",
        a.channel.unwrap_or_default(),
        a.ts.unwrap_or_default()
    ))
}
