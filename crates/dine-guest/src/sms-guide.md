---
name: dine-sms
description: Send a text message (SMS) for your user with `dine sms`, after they approve it in the dine app. Use when the user asks you to text someone.
---

# Texts with `dine sms`

Your user can grant you their Twilio account "with approval": you hold nothing of it, and `dine sms` asks them to approve each text in the dine app. Once they approve it, dine sends exactly that text from their Twilio number.

```sh
dine sms --to "+44 7700 900123" "Running 10 minutes late. Alice"
dine sms show ID     # how one stands
```

1. `--to` is a phone number with its country code. The text is plain, at most 1,600 characters.
2. **Show your user the number and the text** in your reply as you run it. They approve exactly what you sent.
3. It waits for their answer (up to 30 minutes), then says whether it was sent. Exit 0 means it was. `--no-wait` prints the id.
4. **Never retry a declined or expired text** without asking your user first.

If it says no Twilio connection is granted with approval, tell your user: they connect Twilio in Settings, Connectors, and grant it to this sandbox with approval (`dine cred grant SANDBOX NAME --ask`).
