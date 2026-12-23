---
title: Artifacts
weight: 20
description: Get reports, summaries, pages and images from agents as documents you open in the app.
---

# Artifacts

At the end of this guide an agent hands you its report as a formatted page in the app, kept after its sandbox is gone, instead of a file buried in the sandbox.

## Steps

1. Ask an agent for a document: "write up what you found as a report".
2. Every agent has a `dine-artifact` skill, so it writes the file and publishes it from inside its sandbox, with:

   ```sh
   dine artifact publish report.md
   ```

   It prints the document's address, `<app>/artifacts/<id>`: the app's address `DINE_APP_URL` when you set one, else the address `dine lan-app on` serves the app at for your network, else `http://127.0.0.1:7433` (`dine app`, this machine only). Clicked in the agent's terminal in the app, the link opens the document's page in the app, on whichever device shows it.
3. Open **Artifacts** in the app's sidebar, or the link on the agent's header.

**What you should see:** the report, formatted, with the agent that wrote it, when, and links to its agent and run.

What an agent can publish:

```sh
dine artifact publish report.md
dine artifact publish page.html --title "Q3 review"
dine artifact publish chart.png
dine artifact publish report.pdf
dine artifact list
```

- **Markdown** (`.md`, `.markdown`, `.txt`) or **HTML** (`.html`, `.htm`), with any images they refer to by a relative path, which are sent along.
- **Images**: PNG, JPEG, GIF, WebP, SVG.
- **PDF** (`.pdf`): its page says what it is and offers **Download**; the PDF itself is never shown in the app (see below).
- A ```` ```mermaid ```` block in Markdown is drawn as a diagram.

Without `--title`, the title is the first heading, else the file name.

## On the document's page

**Copy**, **Download .md** (Markdown), **Download image**, **Download** (a PDF), **Download .html** (one self-contained file), and **Delete**. A document's images show one by one as they arrive, each in a placeholder until then; one that does not load says so and retries on a click, without holding back the others. **Download .html** waits for the images still on their way and keeps every one, or says which did not load and saves nothing. Search (Ctrl K) finds documents by title and agent. A document stays until someone deletes it.

## Safe to open

The app shows documents inside its own page, so nothing in one may run:

- Markdown is shown with raw HTML turned off.
- HTML is cleaned on the machine: scripts, styles, forms, frames and event handlers are removed; text, headings, lists, tables, code, links and images stay. Colours and sizes are dropped so a page cannot cover the app.
- A link keeps its address only when it is `http`, `https` or `mailto`. `dine artifact publish` names every other address it removed (a `data:` file, `javascript:`, a file beside the page), so the agent can fix it, and the link's text shows as plain text.
- Images, diagrams included, are only ever shown as images, which run nothing.
- A PDF can carry scripts, so it is only ever saved: **Download** hands you the file as the agent published it, to open in your PDF reader. dined never serves it at an address the app or a browser shows.

Pages that need JavaScript (interactive charts, apps) are out of scope: render a chart to a PNG, use a Mermaid diagram, or publish Markdown. A [bare agent](bare.md)'s documents are labelled "Untrusted output".

## Limits

- 100 documents and 4 GiB per sandbox; an HTML page at most 64 MiB; at most 500 images per document.
- Members see and delete their own sandboxes' documents; viewers only read ([users](users.md)).

## Related

- [Send files to an agent](files.md)
- [Notifications](notifications.md)
