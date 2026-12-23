//! Twilio's REST API, for a Twilio connection (`ACCOUNT_SID:AUTH_TOKEN` or
//! `ACCOUNT_SID:API_KEY_SID:API_KEY_SECRET`): whose account it is, the
//! number it sends texts from, and sending one text its owner approved
//! (`daemon::approvals`). Its credentials go only in requests dined makes:
//! it is granted to sandboxes only with approval.

use dine_proto::approvals::Sms;

/// Twilio's address: [`BASE`], or `DINE_TWILIO_API` (tests), set in
/// dined's own environment, which no sandbox reaches.
pub const BASE: &str = "https://api.twilio.com";

pub fn base() -> String {
    std::env::var("DINE_TWILIO_API").unwrap_or_else(|_| BASE.into())
}

/// The account and the Basic credentials of `token`.
struct Creds {
    account: String,
    user: String,
    secret: String,
}

fn creds(token: &str) -> anyhow::Result<Creds> {
    let sid = |s: &str, prefix: &str| {
        s.len() == 34 && s.starts_with(prefix) && s[2..].bytes().all(|b| b.is_ascii_hexdigit())
    };
    let parts: Vec<&str> = token.trim().split(':').collect();
    let (account, user, secret) = match parts.as_slice() {
        [a, s] if sid(a, "AC") => (*a, *a, *s),
        [a, k, s] if sid(a, "AC") && sid(k, "SK") => (*a, *k, *s),
        _ => anyhow::bail!(
            "paste the Twilio credentials as ACCOUNT_SID:AUTH_TOKEN or ACCOUNT_SID:API_KEY_SID:API_KEY_SECRET"
        ),
    };
    if secret.is_empty() || secret.len() > 256 || !secret.bytes().all(|b| b.is_ascii_graphic()) {
        anyhow::bail!("the Twilio secret is not one");
    }
    Ok(Creds {
        account: account.to_owned(),
        user: user.to_owned(),
        secret: secret.to_owned(),
    })
}

/// A request to `path` under the account. Nothing secret is in an error.
async fn call(
    http: &reqwest::Client,
    c: &Creds,
    path: &str,
    form: Option<&[(&str, &str)]>,
) -> anyhow::Result<serde_json::Value> {
    let url = format!(
        "{}/2010-04-01/Accounts/{}{path}",
        base().trim_end_matches('/'),
        c.account
    );
    let req = match form {
        None => http.get(&url),
        Some(f) => {
            let body: String = form_urlencoded::Serializer::new(String::new())
                .extend_pairs(f.iter().copied())
                .finish();
            http.post(&url)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(body)
        }
    };
    let r = req
        .basic_auth(&c.user, Some(&c.secret))
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Twilio could not be reached"))?;
    let status = r.status().as_u16();
    let bytes = crate::avatar::capped(r, 256 * 1024)
        .await
        .unwrap_or_default();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    match status {
        200..=299 => Ok(v),
        401 | 403 => {
            anyhow::bail!("Twilio refused the credentials: they may be revoked or mistyped")
        }
        s => {
            let why: String = v["message"]
                .as_str()
                .unwrap_or("")
                .chars()
                .filter(|c| !c.is_control())
                .take(200)
                .collect();
            anyhow::bail!("Twilio answered HTTP {s}: {why}")
        }
    }
}

/// Whose `token` is: the account's id and name, and the numbers it can
/// send texts from. Refused when it has none.
pub async fn whose(
    http: &reqwest::Client,
    token: &str,
) -> anyhow::Result<(String, String, Vec<String>)> {
    let c = creds(token)?;
    let account = call(http, &c, ".json", None).await?;
    let name: String = account["friendly_name"]
        .as_str()
        .unwrap_or("Twilio")
        .chars()
        .filter(|c| !c.is_control())
        .take(60)
        .collect();
    let numbers = sms_numbers(http, &c).await?;
    if numbers.is_empty() {
        anyhow::bail!(
            "the Twilio account {name} has no phone number that can send SMS: buy one with SMS in Twilio's Console, then connect again"
        );
    }
    Ok((c.account, name, numbers))
}

async fn sms_numbers(http: &reqwest::Client, c: &Creds) -> anyhow::Result<Vec<String>> {
    let v = call(http, c, "/IncomingPhoneNumbers.json?PageSize=50", None).await?;
    Ok(v["incoming_phone_numbers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| n["capabilities"]["sms"].as_bool() == Some(true))
        .filter_map(|n| n["phone_number"].as_str())
        .filter(|n| dine_proto::calls::valid_number(n))
        .map(str::to_owned)
        .collect())
}

/// Sends `m` from `from`, which must still be one of the account's numbers
/// that can send texts. Returns the message's id.
pub async fn send(
    http: &reqwest::Client,
    token: &str,
    from: &str,
    m: &Sms,
) -> anyhow::Result<String> {
    let c = creds(token)?;
    if !sms_numbers(http, &c).await?.iter().any(|n| n == from) {
        anyhow::bail!(
            "{from} is no longer a number of the Twilio account that can send texts; nothing was sent"
        );
    }
    let v = call(
        http,
        &c,
        "/Messages.json",
        Some(&[("To", &m.to), ("From", from), ("Body", &m.text)]),
    )
    .await?;
    Ok(v["sid"].as_str().unwrap_or("").chars().take(64).collect())
}
