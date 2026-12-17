# Notification email design

The HTML half of a notification email (`crates/dine/src/notify/email.rs`):

- A centred card, 580 px at most, on a light grey ground, in the system font.
- An agent's message is Markdown rendered as prose (`notify/prose.rs`). Other
  notices show their short preview as a monospace block.
- A single notice does not repeat its subject; a digest, or an email with a
  subject of its own, names each notice.
- One "Open in dine" button per notice, built from a table cell so Outlook
  draws it too. Settings links sit small and grey below the card.
- Styles are inline. A `<style>` block adds dark-mode colours for apps that
  honour `prefers-color-scheme` and trims padding on phones; apps that force
  dark mode invert the light colours cleanly.

Screenshots (Chromium, desktop 1000 px and phone 375 px):

| | Light | Dark | Forced dark |
|---|---|---|---|
| Single, desktop | ![](../images/email/single-1000-light.webp) | ![](../images/email/single-1000-dark.webp) | |
| Single, phone | ![](../images/email/single-375-light.webp) | ![](../images/email/single-375-dark.webp) | ![](../images/email/single-375-forced.webp) |
| Digest, desktop | ![](../images/email/digest-1000-light.webp) | ![](../images/email/digest-1000-dark.webp) | |
| Digest, phone | ![](../images/email/digest-375-light.webp) | ![](../images/email/digest-375-dark.webp) | ![](../images/email/digest-375-forced.webp) |
