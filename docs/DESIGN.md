# stacks — design

A local, single-user literature library: mostly academic papers, plus some web pages and social
posts. Agents use it through the CLI; people use the web page (`stacks serve`) and the Chrome
button.

## Decisions

| Area | Decision |
|---|---|
| Language | Rust core (single `stacks` binary). Document conversion runs **external commands** (MinerU for PDF, Defuddle for HTML), so heavy Python/Node dependencies stay out of the core. |
| Source of truth | **Folders on disk**, one per item. SQLite is a rebuildable index. |
| Agent interface | CLI with JSON output (text for `read`, `note`, `export`, `guide`). The web UI is a thin layer over the same library code. |
| Network | Fetch freely (Crossref, arXiv, Semantic Scholar, PubMed, Library of Congress, Open Library, DOI resolution, page downloads). All processing is local. |
| Converted text | Prefer structured sources (arXiv HTML, a paper's own full-text page) over PDF OCR; fall back to the PDF converter. |
| IDs | Citekeys (`vaswani2017attention`) are the folder names: `{first author family}{year}{first significant title word}`, lowercased ASCII, with `a`, `b`, … on collisions. Web items without authors use the site name. `stacks rename` changes one. |
| Metadata | One `meta.toml` per item: CSL-JSON field names plus a `[stacks]` table. One `DOI` (the published one when known). BibTeX and CSL-JSON are exports. |
| Kinds | `paper` or `web` (web pages and social posts; the CSL `type` tells them apart). |
| Tags | Hierarchical strings with `/` (`status/to-read`, `project/thesis/ch2`). A tag filter matches the tag and its children. Reading status is a tag convention (`status/to-read`, `status/reading`, `status/read`). |
| Notes | One free-form `notes.md` per item. |
| Duplicates | Detected on add (DOI, arXiv id, PubMed id, ISBN, normalized title + year, normalized URL for web items, file sha256). A match stores the new file as another version of the existing item. |
| Processing | `add` is fast; a background worker converts. The queue is the items whose `[stacks.conversion] status` is `pending`; there is no jobs table. |
| Search | SQLite FTS5. |
| Library | One library root, git-friendly (text files diff cleanly, the index is gitignored). Git is up to the user. |

## Library layout

```
~/Stacks/                         # library root (--library, $STACKS_LIBRARY, an enclosing library, or ~/Stacks)
  stacks.toml                     # configuration (assets/stacks.toml is the commented template)
  .gitignore                      # ignores .stacks/
  converters/                     # mineru.sh, defuddle.sh (written by `stacks init`)
  .stacks/
    index.sqlite                  # rebuildable with `stacks reindex`
    worker.lock                   # held by the running worker
    logs/                         # worker.log, <key>.<converter>.log
    trash/                        # removed items: <key>-<timestamp>
    tmp/                          # conversion work folders
  items/
    vaswani2017attention/
      meta.toml                   # citation and app metadata (source of truth)
      original.pdf                # primary original (or original.html)
      versions/                   # other versions, e.g. after a duplicate merge
      source/                     # structured source used for conversion (arxiv.html or page.html)
      content.md                  # markdown for reading and search (generated)
      images/                     # images referenced from content.md
      notes.md                    # notes (optional)
```

- Files are written atomically (temp file, then rename). Conversion output is built in
  `.stacks/tmp/` and then swapped in.
- People and agents may edit `meta.toml` and `notes.md` by hand; every command notices changed
  files by their modification times. A folder whose `meta.toml` cannot be read is left out of the
  index and reported on stderr as `{"warning": {"key", "message"}}` by every CLI command
  (`stacks doctor` lists them too).
- `content.md` and `images/` are derived (`stacks reconvert` makes them again).
- File paths in `meta.toml`, `set cover` and web requests must stay inside the item folder
  (`util::is_inside`).
- `stacks.toml` rejects settings it does not know, so a typo is an error, not a silent default.

## `meta.toml`

```toml
# CSL-JSON field names. Typed in code: type, title, author, editor, issued, container-title,
# DOI, URL, abstract. Any other CSL field (volume, page, publisher, accessed, ...) is kept as is.
type = "article-journal"
title = "Attention Is All You Need"
author = [
  { family = "Vaswani", given = "Ashish" },
  { family = "Shazeer", given = "Noam" },
]
issued = { date-parts = [[2017, 6, 12]] }
container-title = "Advances in Neural Information Processing Systems"
DOI = "10.5555/..."
URL = "https://arxiv.org/abs/1706.03762"
abstract = "..."
volume = "30"

[stacks]                         # the citekey is the folder name; it is not stored here
kind = "paper"                   # paper | web
tags = ["status/to-read", "project/thesis/ch2"]
added = "2026-11-15T10:12:00Z"
source = "https://arxiv.org/abs/1706.03762"   # what was passed to `add`
arxiv = "1706.03762"
needs_review = false             # true when the metadata was guessed
cover = "images/fig1.png"        # optional: the figure the web UI shows as the cover

[stacks.conversion]
status = "done"                  # none | pending | running | done | failed
converter = "arxiv-html"
from = "source/arxiv.html"       # which file produced content.md
at = "2026-11-15T10:13:40Z"
# error = "..."                  # last failure (tail of the converter log)

[[stacks.files]]
path = "original.pdf"
role = "primary"                 # primary | version | source
sha256 = "..."
label = "arxiv"
source = "https://arxiv.org/pdf/1706.03762v7"
```

## Adding items

`stacks add <input>` takes a DOI, an arXiv id or URL, a PubMed id (`pmid:<n>` or a PubMed
address), an ISBN (10 or 13 digits, check digit verified), any other URL, or a local PDF/HTML
file.

1. **Identify.** A local PDF: look for a DOI or arXiv id in its first pages (poppler's
   `pdftotext`/`pdfinfo`), else search Crossref with its first page; otherwise guess from the
   PDF's metadata or file name and set `needs_review = true`. A found identifier or search
   result only counts when its title shows in the first pages, with its words together (a
   short title of common words is scattered through almost any paper). A search result must
   also be the PDF's own Title field, when the text shows that title too.
2. **Metadata.** DOI → Crossref (Semantic Scholar as fallback). arXiv → the arXiv API (plus the
   published DOI if there is one). PubMed id → NCBI's efetch; a record with a DOI then takes
   the DOI path, and its `PMID`/`PMCID` are kept. ISBN → the Library of Congress catalogue
   (MARCXML over SRU), else Open Library; a book is a paper with CSL type `book`, so without a
   file it waits for its PDF like any other paper. Other URLs → a known paper landing page takes the paper path;
   anything else is read from `citation_*` tags, JSON-LD, OpenGraph, `<time>` and the URL.
3. **Duplicates.** Match against the index; a match stores the new file in the existing item (or
   does nothing for an identical file) and reports `merged` or `exists`.
4. **Original.** arXiv PDF; for DOIs an open-access PDF where one is found (publisher link,
   Semantic Scholar, Unpaywall when `[network] unpaywall_email` is set); web pages as a
   `monolith` single-file snapshot. `--file` supplies the original by hand (a PDF, or the HTML of
   a login-walled page saved from the browser).
5. **Structured source** when there is one goes to `source/`: arXiv HTML, or for a paper whose
   page names itself in `citation_fulltext_html_url` and shows at least 15,000 characters of
   text, the page itself (`source/page.html`, label `fulltext-html`).
6. **Write** the folder with conversion `pending`, index it and start a worker. `--wait` blocks
   until the conversion finishes (`--timeout` seconds at most) and exits with 1 if it failed; the
   same flags work on `attach` and `reconvert`.

A paper is only useful with its full text. A paper with no stored file is **waiting for its
PDF**: `"waiting": true` in the `add` result and in `show`, `stacks list --waiting`, and
`GET /api/waiting`. A PDF that arrives later for the same paper is stored in it by the usual
duplicate matching. Web items are never "waiting".

Three ways in: the Chrome button (below), `stacks add` by an agent, and (not built yet) PDFs
dropped on the web page. When `stacks add <link>` cannot get the PDF (paywall, bot check), the
agent tells the user to open the link in Chrome and click the button.

Web items: the original is a monolith snapshot (`-j -M`: no scripts, deterministic, so an
unchanged page dedups by sha256), or the page as the browser rendered it. Saved HTML is run
through monolith to inline local assets unless it already is a SingleFile/monolith file; its URL
comes from the canonical link or the "saved from" header. URLs are compared normalized (https,
no `www`, fragment or tracking parameters).

## The Chrome button (`extension/`)

Chrome and Chromium-based browsers, Manifest V3, loaded unpacked. `stacks extension` writes the
files (carried inside the binary) to a per-user folder (`--dir` for another), opens
`chrome://extensions` in Google Chrome (unless `--no-open`) and prints the one step left: turn
on "Developer mode" and drag the folder onto the page. Branded Chrome ignores
`--load-extension` since version 137, so a command cannot do that step.

The button posts to `stacks serve` (default `http://127.0.0.1:7878`, changeable in the popup's
settings). Opening the popup saves the tab, with `status/to-read`; the popup then shows the
item, lets the user change its status and tags, and offers Remove for an item it just added. It
also lists the papers still waiting for their PDF, and the number on the toolbar button counts
them. The extension keeps no memory of saved tabs: opening the popup again saves again, and the
server answers `exists`.

How a click travels: the popup asks the extension's background worker to save the tab, so the
save finishes even if the popup closes. The worker runs `readPage` in the tab (address, whether
it is a PDF, candidate PDF links from `citation_pdf_url`, `<link rel=alternate
type=application/pdf>` and links labelled as PDFs, the rendered HTML) and posts to
`/api/capture`:

- On a PDF tab, the browser re-reads the PDF (from its cache, with the user's logins) and sends
  it; stacks identifies it like a local PDF (a PDF with no DOI or arXiv id is added with
  `needs_review = true`, and the popup says so).
- On a paper's page, stacks reads the paper's details from the page and fetches the PDF itself
  when it can. If the paper is still waiting, the extension downloads the page's PDF links as
  the user and sends them to `/api/items/<key>/pdf` until one shows the paper's title in its
  first pages. Wiley and Atypon "PDF" links open a viewer, so the extension also tries their
  direct-download addresses (`variants` in `background.js`; not checked against those sites).
- On any other page, the page as rendered becomes the web item's original, so login-walled
  and script-rendered pages keep their content.

The extension needs access to all `http`/`https` sites to download PDFs with the user's cookies;
it only acts when the popup is opened.

## Security

Reviewed twice (2026-11-19). The page being saved is not trusted, and neither is any other web
site.

- `stacks serve` has no login, so it refuses what another site's page could send. `Host` must
  be an IP address, `localhost` or a name in `[web] hosts`; this stops a site whose name is
  re-pointed at 127.0.0.1 (DNS rebinding) from reading or changing the library. Requests that
  change something are refused when their `Origin` is another site; `chrome-extension://`
  origins are accepted. Both checks are in `guard` in `src/web.rs`. Writes must also be
  `application/json` posts, which another site's page cannot send without a CORS preflight
  (which is not answered).
- PDF links come from the page. The extension does not download a link that points at this
  computer or the local network unless the page is served from that same host and port, applies
  the same rule to where a redirect ended, stops at 150 MB or two minutes, and drops anything
  that is not a PDF.
- stacks itself also follows links it did not get from the user: the PDF a page or a lookup
  service names, and the images of a converted page. `Http::get_found` in `src/remote.rs` is
  for those. It refuses local addresses (unless the page is on that same host), leaves local
  addresses out of name lookups so a public name pointed at 127.0.0.1 gets no connection, and
  refuses redirects into the local network. `Http::get`, for addresses the user gave, may reach
  the local network but refuses a redirect from a public address into it. Every download stops
  at 256 MB.
- Saved pages (and SVG) are served with `Content-Security-Policy: sandbox`, so scripts in them
  do not run. File paths are confined to the item folder. The popup builds its display from
  text nodes only and links only to `http(s)` addresses.
- Every reply from `stacks serve` forbids other sites from embedding it (`X-Frame-Options`,
  `Cross-Origin-Resource-Policy`). The library page carries a content security policy
  (`PAGE_POLICY` in `src/web.rs`): only its own scripts and the math typesetter run. The policy
  names the KaTeX version, so change both together (a test checks this).
- Converted text is rendered with `pulldown-cmark` and sanitized with `ammonia`; ids in it get
  an `n-` prefix, so the text cannot carry an id the page uses.
- Accepted risk: saving a web page runs monolith, which downloads the page's images and styles
  itself. A page can point those at the local network, directly or through a redirect, and
  monolith will request them. Nothing comes back to the page; the result lands in the saved
  copy. monolith has no option to prevent this short of `-I`, which saves pages without images
  or styles. (monolith does ignore `file:` links in a page from the web; checked with 2.12.0.)
- Accepted risk: a page the user saves can make the extension download a PDF from another site
  with the user's logins, by redirecting one of its own links. The file goes only to the user's
  own library; the title check makes a wrong file unlikely, not impossible. Publishers redirect
  to other hosts for real PDFs, so this cannot be blocked without breaking the main use.
- Saving a page stores what the browser shows, including anything private on it.

Not verified: PDF download on publisher sites that need a login (only arXiv and PLOS pages were
tried), and the Wiley/Atypon address rewrites.

## Conversion

Converters are external commands with a fixed contract:

```
<command...> <input-file> <out-dir>
  → writes <out-dir>/content.md and <out-dir>/images/*
  → exit 0 on success; the tail of its output becomes conversion.error on failure
```

They are set in `stacks.toml` (`[converters] pdf`, `html`, `timeout_secs`); a relative path with
a `/` is relative to the library root. They get `STACKS_SOURCE_URL`, `STACKS_LIBRARY` and
`STACKS_CONVERTER` in their environment; their output goes to
`.stacks/logs/<key>.<converter>.log`. Order per item: structured source (arXiv HTML, a full-text
page), then the primary original; if one fails the next is tried. A full-text page that converts
to fewer than 1,500 words counts as failed (an abstract-only page), so the PDF is used.

- `converters/mineru.sh` runs MinerU, pinned in `tools/mineru/` (a uv project with a lockfile),
  via `uv run --project $STACKS_MINERU_PROJECT --frozen` (the flake's dev shell sets it), or a
  `mineru-kit` binary from `$STACKS_MINERU` or PATH. It explains what is missing when it cannot
  find MinerU.
- `converters/defuddle.sh` runs a pinned Defuddle through `npx`. It also converts arXiv HTML,
  which stacks first cleans up (`<object>` SVG figures become `<img>`, math and links in
  headings are unwrapped, the abstract heading becomes an h2, and equations whose TeX holds
  LaTeXML's TikZ internals are rebuilt with the labeled braces as `\underbrace`, and tables
  LaTeXML wrote as spans become real table elements). Afterwards
  it undoes the markdown escaping Defuddle applies to the TeX in headings.
- After any converter, stacks copies or downloads every referenced image into `images/` (also
  `data:` URIs) and rewrites the links, restores a `# Title` heading the extractor dropped, and
  prepends a small TOML (`+++`) frontmatter (citekey, title, authors, year, source). When
  Defuddle finds no text (script-only pages such as Bluesky), `content.md` is made from the
  page's metadata (converter `page-meta`).

Worker: `stacks worker` converts items one at a time (GPU-bound), oldest `pending` first, and
exits when the queue is empty; one worker at a time holds `.stacks/worker.lock`. `add`,
`attach`, `reconvert`, `reindex` and the web API start a detached worker when they queue
something and none is running. A worker that finds items still `running` at startup requeues
them (the previous worker crashed). A reconvert requested while an item is converting leaves it
`pending`, so it is converted again. The queue is `stacks list --status pending --status
running`; a failed item's error is in `stacks show <key>` (`conversion.error`). Losing the index
is safe: the queue lives in `meta.toml`, and `reindex` requeues items marked `done` whose
`content.md` is missing.

## Index (`.stacks/index.sqlite`)

A disposable cache; a schema version mismatch drops and rebuilds it.

- `items`: key, kind, title, normalized title, year, short authors, added, conversion status,
  needs_review, cover (chosen, else the first figure) and whether it was chosen, venue, the
  abstract's first sentence, and a freshness stamp (the mtimes of `meta.toml`, `notes.md`,
  `content.md`)
- `ids` (item, scheme, value): `doi`, `arxiv`, `url` (web items, normalized), `sha256` (stored
  files), for duplicate matching and key lookup
- `tags` (item, tag)
- `fts`: FTS5 over title, authors, abstract, tags, notes and content

Outlines are computed from `content.md` when needed (with `pulldown-cmark`, the same parser the
reader uses, so outline ordinals match the reader's heading ids), not stored. Every command first
re-indexes items whose files changed; `stacks reindex` rebuilds from scratch.

## Web UI (`stacks serve`)

`src/web.rs` serves the files in `assets/web/` (embedded in the binary; set `STACKS_WEB_DIR` to
serve them from disk while developing) and a JSON API, with `tiny_http` and a few threads, each
with its own `Library`; each re-syncs the index from disk at most every 2 s.

| Route | |
|---|---|
| `GET /api/home` | reading, to-read, collections (with counts and covers), all tags |
| `GET /api/search?q=` | free text + inline `#tags`; per item up to 3 passages with their section |
| `GET /api/items/<key>` | the item as `stacks show` gives it, plus `notes` and `notes_html` |
| `GET /api/items/<key>/content` | `content.md` as sanitized HTML + outline |
| `GET /api/lookup?text=&title=&year=` | a reference from a paper's reference list: its DOI/arXiv id and the library item it names |
| `POST /api/items/<key>/{status,tags,notes}` | edits; each returns the new details |
| `POST /api/capture` | the browser button: `{url, html?, pdf?, tags?}` (`pdf` is base64) → `{result, item}`; `result` is what `stacks add` prints |
| `POST /api/items/<key>/pdf` | `{pdf, source?, force?}`: store a PDF in an item; 409 if its first pages do not show the item's title (unless `force`) |
| `POST /api/items/<key>/remove` | move the item to the trash (the popup's Remove) |
| `GET /api/waiting` | papers waiting for their PDF, each with the address to get it from |
| `GET /files/<key>/<path>` | a file in the item folder (images, the original) |

- **Home** is driven by tags: `status/reading`, `status/to-read`, and collections = tags under
  `[web] collections` (default `collection`), nested by `/`.
- **Cover**: `[stacks] cover`, chosen by an agent (`stacks set <key> cover <path>`; `show`
  lists `figures` with captions; `list --no-cover` finds items without one). Unset falls back to
  the first figure in `content.md`. Images under 200 px on their longest side are publisher
  badges ("Check for updates", CrossMark, licence icons), not figures, and are skipped.
- **Figures**: the details sheet shows every figure from `show`'s `figures`, starting at the
  cover, with its caption and section; arrows, arrow keys or the thumbnails step through them,
  and "Show in paper" opens the reader at that image (`#/read/<key>?f=<path>`). The sheet
  shows captions whole; `stacks show` cuts them at 400 bytes, with `…`.
- **Search** is FTS5 with the last word as a prefix while typing. Passages are cut around the
  query terms from the abstract, notes and `content.md` and labelled with their section; a
  passage opens the reader at that section.
- **Reader**: `content.md` rendered with `pulldown-cmark` and sanitized with `ammonia`;
  headings get `id="s<outline ordinal>"`; math (in the text and the section list) is typeset
  in the browser with KaTeX, after `assets/web/tex.js` rewrites TeX that LaTeX accepts and
  KaTeX does not (`\color[rgb]{…}`, a repeated `\tag`, `\hdots`, `\pagecolor`).
  `node tools/check-math.js` typesets every equation in the library the same way (against a
  running `stacks serve`) and lists the ones that fail, grouped by error.
- The server binds to `[web] bind` (default 127.0.0.1:7878) or `--bind`.
- Not in the UI (CLI only): editing metadata, choosing the cover, adding items other than
  through the browser button.

## CLI

`stacks --help` and `stacks <command> --help` are the reference. Output is JSON except for
`read`, `note`, `export` and `guide`. Errors, usage errors included, are JSON on stderr
(`{"error": {"code", "message"}}`) with exit code 2 for `invalid_input`, 3 `not_found`, 4
`conflict`, 5 `not_ready`, and 1 otherwise. `--help` and `--version` print to stdout and exit 0.

The guide for agents is `skills/stacks/AGENTS.md`, printed by `stacks guide` and shipped with
the Claude Code skill (`skills/stacks/SKILL.md`).

## Code structure

One crate, `stacks` (library + binary):

- `library` (folders, sync), `meta` (meta.toml), `index` (SQLite + FTS5), `citekey`, `ident`
  (DOI/arXiv/URL parsing), `outline`, `config`, `util`, `error`.
- `remote` (HTTP; Crossref, arXiv, Semantic Scholar, Unpaywall, PubMed, Library of Congress,
  Open Library; local PDF identification),
  `page` (HTML metadata, monolith snapshots), `ingest` (add, attach, capture, duplicates).
- `convert` (converter runner, arXiv HTML cleanup, image localization), `worker` (queue, lock,
  wait).
- `ops` (show, read, tag, notes, set, rename, rm, reconvert, reindex, doctor), `export` (BibTeX,
  CSL-JSON), `web` (`stacks serve`), `extension` (embeds `extension/` and installs it),
  `main.rs` (the clap CLI).
- `converters/`: the MinerU and Defuddle adapters. `extension/`: the Chrome button —
  `background.js` (the save), `popup.*` (the result, status, tags, waiting list), `api.js`
  (talking to `stacks serve`).

## Open questions

- arXiv HTML coverage is incomplete (LaTeXML failures), so the PDF fallback must stay robust.
- MinerU 4 has a `--remote` mode that uploads to mineru.net; the adapter never passes it. The
  converter contract allows swapping in another local OCR model without touching the core.
- Social media pages are often login-walled or script-rendered; the browser button covers them.
- Later: an MCP server, PDF drop on the web page, a DOI field for guessed items, embeddings,
  figure descriptions, Zotero/BibTeX import.
