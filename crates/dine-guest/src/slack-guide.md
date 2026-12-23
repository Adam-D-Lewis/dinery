---
name: dine-slack
description: Post a Slack message for your user with `dine slack post`, after they approve it in the dine app. Use when the user asks you to post, announce or reply in Slack and no other way to post is granted to you.
---

# Slack with `dine slack post`

Your user can grant you a Slack connection "with approval": you hold nothing of it, and `dine slack post` asks them to approve each message in the dine app. Once they approve it, dine posts exactly what they saw, as plain text (Slack's markup and links are not turned into anything, no previews, no mentions made of names).

```sh
dine slack post --channel '#releases' "Deploy of v2.4.1 is done. All checks are green."
printf '%s\n' "$NOTES" | dine slack post --channel C0123ABC -   # text from stdin
dine slack show ID     # how one stands
```

1. `--channel` is a channel's name (`#releases`) or id (`C0123ABC`). The bot must be in the channel.
2. **Show your user the message** and the channel in your reply as you run it. They approve exactly what you sent.
3. It waits for their answer (up to 30 minutes), then says whether it was posted. Exit 0 means it was. `--no-wait` prints the id.
4. **Never retry a declined or expired message** without asking your user first. `--cred NAME` picks one of several Slack connections.

If it says no Slack connection is granted with approval, tell your user: they connect Slack in Settings, Connectors, with a token that may post (`chat:write`), and grant it to this sandbox with approval (`dine cred grant SANDBOX NAME --ask`).
