---
name: dine-artifact
description: Publish a report, summary, page or other document for your user to open in the dine app, with `dine artifact publish`. Use whenever you are asked to produce a report, write-up, summary, page or document, so the user gets it as a formatted page instead of a file buried in the sandbox.
---

# Publishing a document with `dine artifact publish`

You run inside a dine sandbox. When you are asked to produce a report, summary, page or any other document, write it to a file and publish it:

```sh
dine artifact publish report.md                       # Markdown
dine artifact publish dashboard.html --title "Q3 sales"  # HTML
dine artifact publish chart.png                       # an image on its own
dine artifact publish report.pdf                      # a PDF, which your user downloads
dine artifact list                                    # what this sandbox published
```

- It prints the document's page in the dine app; give that link to the user. The user can copy it, download it (.md or .html) and delete it there.
- It is kept on this machine after this sandbox is deleted, until the user deletes it. Only the user who owns this sandbox (and the fleet's owners) can see it.
- Markdown (`.md`, `.markdown`, `.txt`), HTML (`.html`, `.htm`, UTF-8), a PDF (`.pdf`), or an image (`.png`, `.jpg`, `.gif`, `.webp`, `.svg`), of any size (a sandbox's documents may take 4 GiB together). Without `--title` the title is the first heading (or HTML `<title>`), else the file name.
- **PDF**: asked for a PDF, publish the PDF itself: its page offers a Download button and the PDF is never shown inside the app. Do not wrap it in an HTML page or a `data:` link.
- Prefer Markdown: headings, lists, tables, links, code blocks, images and Mermaid diagrams all render.
- **Images**: reference image files beside the document by relative path, `![Flow](diagram.png)` in Markdown or `<img src="img/a.svg">` in HTML. `dine artifact publish` sends them along with it. They must be inside the document's folder (or below it): a path with `..` or a symlink out of it is refused. PNG, JPEG, GIF, WebP and SVG all work, as do `https:` and `data:image/...` images. SVG is shown as an image, so scripts and event handlers in it never run.
- **Diagrams**: a ```` ```mermaid ```` block in Markdown is drawn as a diagram in a fixed hand-drawn style (Fira Sans, lavender boxes); a front matter `config:` block is ignored. Use `<b>` in labels for emphasis and these `classDef`s for colour:

  ```
  classDef box fill:#E0E7FF,stroke:#4338CA,color:#312E81
  classDef ext fill:#FEF3C7,stroke:#B45309,color:#78350F,stroke-dasharray:6 4
  classDef chan fill:#EDE9FE,stroke:#7C3AED,color:#4C1D95
  classDef good fill:#ECFDF5,stroke:#059669,color:#064E3B
  classDef store fill:#E0F2FE,stroke:#0369A1,color:#0C4A6E
  classDef old fill:#F3F4F6,stroke:#6B7280,color:#374151,stroke-dasharray:6 4
  classDef refused fill:#FEE2E2,stroke:#B91C1C,color:#7F1D1D
  ```

  `box` for your own components, `ext` for outside systems, `chan` for channels and queues, `good` for the outcome you want, `store` for storage, `old` for what is going away, `refused` for what is blocked. A diagram that does not parse shows its source and the error.
- HTML is shown inside the app with a strict sanitiser: no scripts, event handlers, iframes, objects, forms, inline `<svg>` markup, `<style>` blocks, classes or ids, and only text styles (`text-align`, `font-weight`, `font-style`, `text-decoration`) survive in `style`. Put SVG in an image file and reference it instead. Anything that needs JavaScript (interactive charts, apps) will not work: draw it as a Mermaid diagram in Markdown, or as an image.
- Links keep their address only when it is `http`, `https` or `mailto`; a `data:` or relative link (a file beside the page) loses it and shows as plain text. `dine artifact publish` lists each one it removed on stderr: link to a web address instead, or publish the file itself.
- Publishing again makes a new document; at most 100 per sandbox.
- If the user also asked to be told, send the link with `dine notify` (see the dine-notify skill).
