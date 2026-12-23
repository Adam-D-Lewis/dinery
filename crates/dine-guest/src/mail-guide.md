---
name: dine-mail
description: Send an email as your user with `dine mail send`, after they approve it in the dine app. Use when the user asks you to send, reply to or forward an email and no other way to send is granted to you.
---

# Email with `dine mail send`

You run inside a dine sandbox. Your user can grant you an email account "with approval": you then hold nothing of it (no token, no placeholder), and `dine mail send` asks them to approve each email in the dine app. Once they approve it, dine sends exactly what they saw, from their account. Nothing is sent without their approval.

```sh
dine mail send --to bob@example.com --cc carol@example.com --subject "Dinner on Friday" \
  "Hi Bob,

See you at 7.

Alice"
printf '%s\n' "$BODY" | dine mail send --to bob@example.com --subject "Notes" -   # body from stdin
dine mail show ID     # how one stands
```

1. **Plain text only**: one subject line, a body, To and Cc addresses (`name@example.com`, at most 20 in all). No attachments, HTML or Bcc.
2. **Show your user the email** (recipients, subject, body) in your reply as you run it. They approve exactly what you sent.
3. `dine mail send` waits for their answer (up to 30 minutes), then prints whether it was sent. Exit 0 means it was sent. `--no-wait` prints the id; check later with `dine mail show ID`.
4. **Never retry a declined or expired email** without asking your user first.
5. If several accounts are granted, `--cred NAME` picks one; the error lists them.

If it says no credential is granted with approval, tell your user: they connect Google with Gmail send access (Settings, Connectors) and grant it to this sandbox with approval (`dine cred grant SANDBOX NAME --ask`, or in the sandbox's settings).
