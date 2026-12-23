---
title: Approve each use
weight: 22
description: Grant a credential with approval, so an agent asks you before each email, Slack message or text it sends, and the sandbox never holds the credential.
---

# Approve each use

At the end of this guide an agent can read and triage your Gmail with its own read-only access, and asks you before it sends anything: you see the whole email in the app, approve or decline it, and only then does dinery send it, from your account. The sandbox never holds the credential that sends, not even as a placeholder.

Slack and texts work the same way ([Slack](#slack), [Texts](#texts) below). A credential is granted to a sandbox one of three ways: not granted, granted (the sandbox gets a placeholder and uses it freely), or **granted with approval** (the sandbox gets nothing; its agents ask for each use with a dinery command, and the machine does what you approved). Phone calls already work this way ([calls.md](calls.md)). Email through Gmail, Slack messages and texts through Twilio can be granted with approval.

## Why a separate credential

Google lets `gmail.modify` and `gmail.compose` send email too, and no Gmail scope allows drafts without sending ([Gmail's send method](https://developers.google.com/workspace/gmail/api/reference/rest/v1/users.messages/send)). So "read and draft, but ask before sending" cannot be one credential. It is two:

- a **read-only** connection (`gmail.readonly`), granted the ordinary way, which `gws` and other tools use inside the sandbox;
- a **send-only** connection (`gmail.send`), granted with approval, which never enters the sandbox.

## Set up

1. Connect Google twice in **Settings**, **Connectors** ([connectors.md](connectors.md#google)): once with Gmail read-only, once with only Gmail **Send email as you**. Each is its own connection, for example `google-alice-gmail-read` and `google-alice-gmail-send` (`dine cred ls` shows the ids).
2. Grant them to the agent's sandbox:

   ```sh
   dine cred grant a1b2c3d4 google-alice-gmail-read           # a placeholder, used freely
   dine cred grant a1b2c3d4 google-alice-gmail-send --ask     # nothing in the sandbox; ask each time
   ```

   A grant with approval does not restart the sandbox. A plain grant of the same credential replaces it (the sandbox then holds a placeholder and sends without asking), and `dine cred revoke` ends either. Only a connection that can send email can be granted with approval, and only to a sandbox of the person whose connection it is: they approve each use. A connection granted with approval cannot be removed until the grant is revoked.

**What you should see:** `dine cred grant ... --ask` says "its agents ask you before each use, and it keeps running". Inside the sandbox nothing names the send-only connection: no variable, no placeholder.

## Approve an email

1. Ask the agent to reply to someone. It runs (agents have a `dine-mail` skill):

   ```sh
   dine mail send --to bob@example.com --cc carol@example.com --subject "Dinner on Friday" "Hi Bob, see you at 7. Alice"
   ```

2. Your bell rings: "Approve an email to bob@example.com?". Open it: the app's **Approvals** page (`/approvals`, or search for Approvals) shows the email in full, from, to, cc, subject and body, with **Approve and send** and **Decline**. From the terminal:

   ```sh
   dine approvals                 # what agents asked, newest first
   dine approvals show ID         # one in full: from, to, cc, subject, body
   dine approvals approve ID      # send it now, as shown
   dine approvals decline ID
   ```

   A request nobody answers expires after 30 minutes. A sandbox can have at most 5 waiting. The sandbox's owner answers (the fleet's owner can also answer from the machine or a device). Finished requests are forgotten after 7 days; the list shows the newest 100.
3. dinery sends it with the send-only connection and your bell says "Sent: Dinner on Friday". The agent's `dine mail send` prints the outcome.

**What you should see:** `dine approvals show ID` after sending says `done` and the Gmail message id; the email is in your Sent folder.

## Slack

1. Make a Slack app for your workspace ([api.slack.com/apps](https://api.slack.com/apps), From scratch). For messages agents post only with your approval, give it only the `chat:write` scope (a bot token, `xoxb-`, posts as the app; a user token scope, `xoxp-`, posts as you). Install it and invite the bot to the channels it may post in. Reading takes other scopes: put them in a second app or token, granted the ordinary way.
2. Connect it in **Settings**, **Connectors**, Slack, or `dine connect slack < token.txt`. dinery asks Slack whose token it is (`auth.test`) and names the connection after the workspace and the bot or person.
3. `dine cred grant SANDBOX slack-... --ask`. Agents run `dine slack post --channel '#releases' "text"`; you approve it as an email.

The message is posted as plain text exactly as shown: Slack's markup (`*bold*`, `<url|text>`, `<!channel>`) is escaped so it shows as written, links get no previews, and names do not become mentions. Before posting, dinery checks with Slack that the token is still the workspace you saw. A channel given by id (`C0123ABC`) is shown as that id: check it is the channel you mean.

## Texts

Vapi, which places [phone calls](calls.md), sends texts only from inside a call, so texts go through [Twilio](https://www.twilio.com) directly.

1. In Twilio's Console, note the Account SID, and make an API key (Account, **API keys & tokens**, **Create API key**, Standard) or use the account's Auth Token. The account needs a number that can send SMS.
2. Connect it in **Settings**, **Connectors**, Twilio, or `dine connect twilio < creds.txt`, with the credentials joined by colons: `ACCOUNT_SID:API_KEY_SID:API_KEY_SECRET` or `ACCOUNT_SID:AUTH_TOKEN`. dinery checks them with Twilio and lists the numbers that can send SMS; texts go from the first.
3. `dine cred grant SANDBOX twilio-... --ask`. A Twilio connection can be granted only with approval: a plain grant is refused, so no sandbox ever holds it. Agents run `dine sms --to "+44 7700 900123" "text"`; you approve it as an email, and see the number it goes from. Each machine sends at most 25 texts a day; a number abroad or a premium one is sent like any other, so read the number before you approve.

## Sandboxes on a worker

A worker never holds a credential granted with approval. A sandbox there asks through its worker; the control plane checks its grant ledger (which records the grant with approval like any other, opened only by your device's signed request), keeps the request, and sends what you approve, from the control plane. Approve it there: the app lists every machine's requests together. A worker cannot ask for a sandbox the ledger gives no such grant, nor read another sandbox's requests. Its sandboxes together have at most 20 requests waiting. A sandbox removed while the control plane is away is told to it again every 30 seconds until it hears, and a request of a machine that left the fleet is never done.

A compromised worker can still keep asking for its sandboxes' grants with approval after you revoke them there (the control plane learns of a revoke from the worker): each request still needs your approval. Remove the worker from the fleet to end them.

## What is sent is what you approved

- dinery builds the email from the fields you saw: To, Cc, Subject and a plain-text body of at most 16 KiB. No Bcc, no HTML part, no attachment, no other header can be added. Addresses are plain `name@example.com` (no display names, commas or quotes), at most 20; the subject is one line.
- Text that shows other than it reads is refused: carriage returns (which write over a line in a terminal), bidi overrides, zero-width and invisible tag characters, line separators. Line feeds and tabs are fine.
- It is sent only from the account you saw: if the connection was replaced since under the same name, nothing is sent.
- The action is done only once, and only while the sandbox still holds the grant with approval: revoking it or removing the sandbox before you approve stops it. A request belongs to the sandbox as it was made: a sandbox made later that happens to get the same id never gets it done. A revoke that lands while the email is already being sent does not recall it.
- If `dined` restarts between your approval and the send finishing, the email is marked failed and not sent again (it may or may not have gone out); check your Sent folder before asking again.
- Who approved and when is kept with the action.

## Not yet

- Gmail sending, Slack posting and texts through Twilio only (Outlook, Teams and others are not built).
- No remembered approvals ("this recipient is fine for an hour"): every email asks.
- Where a provider cannot split the risky action off (Google Calendar invites, Drive sharing), a credential that can do it lets the agent do it freely; grant only read-only access to those.

## Related

- [Credentials and connectors](connectors.md)
- [Phone calls](calls.md), approved the same way
- [Security](security.md)
