# stacks

A local, single-user literature library. Papers and web pages live in plain folders; a SQLite
index makes them searchable; a CLI with JSON output is the interface for agents, and a web page
and a Chrome button are the interface for people. [docs/DESIGN.md](docs/DESIGN.md) describes how
it works.

![The home page: papers you are reading and your to-read list](docs/screenshots/home.png)

## Setup

```bash
nix develop                         # Rust, poppler, Node, uv, monolith; sets STACKS_MINERU_PROJECT
cargo install --path .
uv sync --project tools/mineru      # optional: otherwise done on the first PDF conversion
stacks init ~/Stacks && export STACKS_LIBRARY=~/Stacks
stacks doctor
```

MinerU (PDF to markdown) is pinned in `tools/mineru` (a uv project with a lockfile) and runs
locally; its first run downloads models into the Hugging Face cache. Outside the dev shell,
export `STACKS_MINERU_PROJECT=<this repo>/tools/mineru` (and have `uv` on PATH), or point
`STACKS_MINERU` at a `mineru-kit` binary. The HTML converter (Defuddle) needs Node.js (`npx`),
and web snapshots need [monolith](https://github.com/Y2Z/monolith) (without it, the raw HTML is
stored and images stay remote).

## Use

```bash
stacks add 10.48550/arXiv.1706.03762 -t status/to-read   # a DOI, with a tag
stacks add https://arxiv.org/abs/1810.04805                # an arXiv id or URL
stacks add pmid:<id>                                        # a PubMed id
stacks add 9780262039246                                    # a book, by ISBN
stacks add paper.pdf                                        # a local PDF or saved HTML page
stacks add https://example.org/post                         # a paper's page or any web page
stacks search attention softmax --tag status/to-read
```

`add` returns at once; a background worker turns each PDF or page into searchable markdown
(for arXiv papers it uses arXiv's HTML version when there is one, and the PDF otherwise).
Commands print JSON. `stacks --help` lists the rest: tags, notes, metadata, BibTeX and CSL-JSON
export, and more.

Agents: [skills/stacks/AGENTS.md](skills/stacks/AGENTS.md) is the guide (also `stacks guide`).
For Claude Code, install the skill with `cp -r skills/stacks ~/.claude/skills/`.

People: `stacks serve` serves the library at http://127.0.0.1:7878: what you are reading, your
to-read list and your collections (tags under `collection/`). Selecting an item shows its
abstract, notes and publication details, and lets you change its reading status, tags and notes.

![An item's details: abstract, reading status and notes](docs/screenshots/details.png)

Search covers the full text as you type and accepts `#tags`; a result opens the built-in reader
at the matching passage.

![Full-text search results with matching passages](docs/screenshots/search.png)

![The reader, with the paper's outline on the left](docs/screenshots/reader.png)

The web page has no login. To use it from your phone, set `[web] bind = "0.0.0.0:7878"` in
`stacks.toml` (or pass `--bind`) on a network you trust, such as Tailscale. The server only
answers requests addressed to an IP address or `localhost`; to open it by a name (such as
`mac.tail1234.ts.net`), list that name under `[web] hosts`. The page loads its font and math
typesetting (KaTeX) from public CDNs and falls back to system fonts and plain TeX without them.

## Chrome button

`extension/` is a Chrome extension that saves the tab you are looking at:

- on a **PDF**, it sends the PDF;
- on a **paper's page**, stacks reads the paper's details and fetches the PDF itself if it can
  (arXiv, open access); otherwise the extension downloads the PDF in your browser, with your
  logins, and sends it;
- on **any other page**, it stores the page as your browser shows it, so pages behind a login
  keep their content.

Items are saved with `status/to-read`; the popup then lets you change the status and tags, or
remove what you just added. A paper whose PDF could not be fetched is "waiting for PDF": open
its PDF in a tab and click the button again. The popup lists the waiting papers, and the number
on the button counts them.

Install: run `stacks extension`. It writes the extension to a per-user folder (`--dir` for
another), opens Chrome's extensions page and (on macOS) shows the folder in Finder. Turn on "Developer
mode" on that page and drag the folder onto it; Chrome does not let a command do that step.
After upgrading stacks, run `stacks extension` again and click the reload arrow on the Stacks
card. The button needs `stacks serve` running; if you changed its address, set it under
"Settings" in the popup. The extension asks for access to all web sites because it downloads
PDFs from publisher sites as you; it only acts when you click it.

## Development

```bash
cargo test        # offline; integration tests use fake converters
cargo clippy --all-targets -- -D warnings
node tools/check-math.js   # with `stacks serve` running: list equations KaTeX cannot typeset
```
