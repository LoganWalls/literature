# stacks — design

A local, single-user literature manager. Primarily academic papers, plus small amounts of blogs and social media. Agents are the primary interface (via CLI); a web UI comes later.

## Decisions

| Area | Decision |
|---|---|
| Language | Rust core (single `stacks` binary). Document conversion via **external commands** (MinerU for PDF, Defuddle for HTML), so heavy Python/Node deps stay out of the core. |
| Source of truth | **Folders on disk.** One folder per item. SQLite is a rebuildable index/cache. |
| Agent interface | **CLI first**, JSON output (text for `read`/`note`/`path`/`export`/`guide`). MCP server / web UI later as thin wrappers over the library crate. |
| Network | Fetch freely (Crossref, arXiv, Semantic Scholar, DOI resolution, page downloads). All processing local. |
| Converted text | Prefer structured sources (arXiv HTML) over PDF OCR; fall back to PDF converter. |
| IDs | **Citekeys** (`vaswani2017attention`) = folder names. Renameable via command. |
| Metadata | One `meta.toml` per item: CSL-JSON field names + a `[stacks]` table for app fields. One `DOI` (the published one when known). BibTeX/CSL-JSON are exports. |
| Tags | Hierarchical strings with `/` namespaces (`status/to-read`, `project/thesis/ch2`). Prefix match = nested collections. Reading status is a convention, not a special field. |
| Notes | One free-form `notes.md` per item. |
| Duplicates | Detect on add (DOI, arXiv ID, normalized title+year) and merge: new file becomes an additional version of the existing item. |
| Processing | `add` is fast; conversion runs in a background worker. The queue is the items whose `[stacks.conversion] status` is `pending`; there is no separate jobs table. |
| Web capture | Single-file HTML snapshot (`monolith`) for public pages; for login-walled pages, the page as the browser rendered it (sent by the browser button) or user-saved HTML. |
| Adding items | An item is complete once stacks has its full text; a paper without a file is **waiting for PDF**. Three ways in: the Chrome button (`extension/`), PDFs dropped on the web page (not built yet), and `stacks add` by an agent. See "Adding items". |
| Search | SQLite FTS5 in v1. Schema leaves room for local embeddings (sqlite-vec) later. |
| Reading | `show` gives metadata + heading outline with token counts; `read` returns whole doc or chosen sections. |
| Library | One library root, git-friendly (text files diff cleanly, index gitignored). Git is user-managed. |
| Import | None in v1. |
| Web UI | `stacks serve`: a small HTTP server in the binary (JSON API + embedded page, no build step). No login; meant for localhost or a private network. See "Web UI". |

## Library layout

```
~/Stacks/                         # library root (configurable; STACKS_LIBRARY env / --library)
  stacks.toml                     # library config: converters, network settings, citekey format
  .gitignore                      # ignores .stacks/
  .stacks/
    index.sqlite                  # items, identifiers, tags, FTS — rebuildable via `stacks reindex`
    worker.lock                   # held by the running worker
    logs/                         # worker.log, <key>.<converter>.log
    trash/                        # removed items land here
    tmp/                          # conversion work dirs
  items/
    vaswani2017attention/
      meta.toml                   # citation + app metadata (source of truth)
      original.pdf                # primary original (or original.html)
      versions/                   # extra versions from dedup merges, e.g. arxiv-v1.pdf, published.pdf
      source/                     # structured source used for conversion (e.g. arxiv.html)
      content.md                  # LLM-friendly markdown (generated)
      images/                     # images extracted for content.md
      notes.md                    # user/agent notes (optional)
```

Rules:
- Files written by `stacks` are atomic (write to temp, rename). Conversion output is built in `.stacks/tmp/` then swapped in.
- Users/agents may edit `meta.toml` and `notes.md` by hand; the index notices via mtime checks.
- `content.md` and `images/` are derived and may be regenerated (`stacks reconvert`).

## `meta.toml`

```toml
# CSL-JSON field names. Typed in code: type, title, author, editor, issued, container-title,
# DOI, URL, abstract. Any other CSL field (volume, page, publisher, accessed, ...) is kept as-is.
type = "article-journal"         # CSL type: article-journal, paper-conference, report, post-weblog, post, webpage, ...
title = "Attention Is All You Need"
author = [
  { family = "Vaswani", given = "Ashish" },
  { family = "Shazeer", given = "Noam" },
]
issued = { date-parts = [[2017, 6, 12]] }
container-title = "Advances in Neural Information Processing Systems"
DOI = "10.5555/..."              # the DOI to cite: the published one when known, else arXiv's
URL = "https://arxiv.org/abs/1706.03762"
abstract = "..."
volume = "30"

[stacks]                         # the citekey is the folder name; it is not stored here
kind = "paper"                   # paper | web | post (social) | other
tags = ["status/to-read", "project/thesis/ch2"]
added = "2026-11-15T10:12:00Z"
source = "https://arxiv.org/abs/1706.03762"   # what was passed to `add`
arxiv = "1706.03762"
needs_review = false             # true when metadata was guessed (e.g. local PDF with no identifier)
cover = "images/fig1.png"        # optional: the figure shown as the item's cover in the web UI

[stacks.conversion]
status = "done"                  # none | pending | running | done | failed  (pending = queued)
converter = "arxiv-html"
from = "source/arxiv.html"       # which input produced content.md
at = "2026-11-15T10:13:40Z"
# error = "..."                  # last failure (tail of converter log)

[[stacks.files]]
path = "original.pdf"
role = "primary"                 # primary | version | source
sha256 = "..."
label = "arxiv"
source = "https://arxiv.org/pdf/1706.03762v7"

[[stacks.files]]
path = "source/arxiv.html"
role = "source"
sha256 = "..."
label = "arxiv-html"
source = "https://arxiv.org/html/1706.03762v7"   # base URL for relative image links
```

Citekey: `{first author family}{year}{first significant title word}`, lowercased ASCII; collisions get `a`, `b`, … suffixes. Web items without authors use site name (`lesswrong2025...`). Format configurable in `stacks.toml`.

## Ingest pipeline (`stacks add <input>`)

`<input>` is auto-detected: DOI, arXiv ID/URL, generic URL, or local file (PDF/HTML).

1. **Resolve identifiers.** Local PDF → extract text of first pages and look for DOI/arXiv ID; fall back to PDF metadata/title (`needs_review: true`).
2. **Fetch metadata.** DOI → Crossref (→ Semantic Scholar fallback). arXiv → arXiv API (plus linked DOI if published). URL → if it's a known paper landing page, route to the paper path; else parse `citation_*` meta tags, JSON-LD, OpenGraph.
3. **Dedup.** Match DOI / arXiv ID / normalized title+year against index. On match: attach the new original as a version of the existing item (or no-op if identical sha256) and report it.
4. **Fetch original.** arXiv PDF; DOI → open-access PDF where discoverable (publisher link, Semantic Scholar OA, Unpaywall if configured); web pages → `monolith` single-file HTML. Missing original is allowed (metadata-only item, attach later with `stacks attach`).
5. **Fetch structured source** when available (arXiv HTML at `arxiv.org/html/<id>`) into `source/`.
6. **Write item folder** with conversion status `pending`, update index, ensure a worker is running. Print the result (citekey, status, notes, conversion).

Flags: `--tag`, `--no-convert`, `--wait` (block until converted), `--key` (override citekey), `--file` (attach a user-saved HTML/PDF to a URL/DOI).

## Adding items (decided 2026-11-18)

Adding something is only useful with its full text, so everything is built around "a PDF (or a
rendered page) arrives". A link alone is a shortcut that works when stacks can fetch the file
itself (arXiv, open access).

| Topic | Decision |
|---|---|
| Waiting | A paper with no stored file is "waiting for PDF": `waiting: true` in `add` output and item details, `stacks list --waiting`, `GET /api/waiting`. A PDF that arrives later for the same paper is stored in it by the usual duplicate matching. |
| Browser | Chrome and Chromium-based browsers only: `extension/` (Manifest V3), loaded unpacked. `stacks extension` writes the files (carried inside the binary) to a per-user folder, opens `chrome://extensions` and shows the folder; the user turns on "Developer mode" and drags the folder in. Branded Chrome ignores `--load-extension` since version 137, so a command cannot do that last step. |
| Connection | The button posts to `stacks serve` (default `http://127.0.0.1:7878`, changeable in the popup). The user keeps the server running; the popup says so when nothing answers. No password, like the rest of the web UI. |
| Button on a PDF tab | The browser re-reads the PDF (from its cache, with the user's logins) and sends it; stacks identifies it like a local PDF. |
| Button on a paper's page | The rendered page is sent; stacks reads the paper's details from it and fetches the PDF itself when it can. If the paper is still waiting, the extension downloads the page's PDF links as the user and sends the first one whose first pages show the paper's title. If none works, the paper stays waiting and the popup says so. |
| Button on any other page | The page as rendered is stored as the web item's original, so login-walled and script-rendered pages keep their content. |
| Tags | One click saves with `status/to-read`; the popup then offers status, tags and Remove (only for an item it just added). |
| PDF with no DOI or arXiv number | Added at once with `needs_review = true`; the popup flags it. A field to paste a DOI is not built yet. |
| Agent and paywalls | `stacks add <link>` that cannot get the PDF leaves the paper waiting; the agent tells the user to open the link in Chrome and click the button. |
| Waiting list | In the popup (with a count on the toolbar button) and for agents via `stacks list --waiting`. Not on the web home page. |
| Phone | Nothing built: the user messages a Claude session on the Mac. |
| Other ways in | Dropping PDFs on the web page (planned, will use `POST /api/capture` and `POST /api/items/<key>/pdf`); handing a file or link to an agent (`stacks add`). |

How a click travels: the popup asks the extension's background worker to save the tab, so the
save finishes even if the popup closes. The worker runs `readPage` in the tab (address, whether
it is a PDF, candidate PDF links from `citation_pdf_url`, `<link rel=alternate
type=application/pdf>` and links labelled as PDFs, the rendered HTML), posts to
`/api/capture`, and, for a waiting paper, tries the PDF links through `/api/items/<key>/pdf`.
The extension needs access to all web sites (`http` and `https` only) to download PDFs with the
user's cookies; it only acts on a click.

Security (reviewed twice, 2026-11-19). The page being saved is not trusted, and neither is any other
web site:

- `stacks serve` has no login, so it refuses what another site's page could send. `Host` must
  be an IP address, `localhost` or a name in `[web] hosts`; this stops a site whose name is
  re-pointed at 127.0.0.1 (DNS rebinding) from reading or changing the library. Requests that
  change something are refused when their `Origin` is another site; `chrome-extension://`
  origins are accepted. Both checks are in `guard` in `src/web.rs`.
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
- Saved pages are served with `Content-Security-Policy: sandbox`, so scripts in them do not run.
  The popup builds its display from text nodes only and links only to `http(s)` addresses.
- Every reply from `stacks serve` forbids other sites from embedding it (`X-Frame-Options`,
  `Cross-Origin-Resource-Policy`). The library page carries a content security policy
  (`PAGE_POLICY` in `src/web.rs`): only its own scripts and the math typesetter run. The policy
  names the KaTeX version, so change both together (a test checks this).
- Ids in converted text get an `n-` prefix, so the text cannot carry an id the page uses.
- Accepted risk: saving a web page runs monolith, which downloads the page's images and styles
  itself. A page can point those at the local network, directly or through a redirect, and
  monolith will request them. Nothing comes back to the page; the result lands in the saved
  copy. monolith has no option to prevent this short of `-I`, which saves pages without images
  or styles. (monolith does ignore `file:` links in a page from the web; checked with 2.12.0.)
- Accepted risk: a page the user clicks the button on can make the extension download a PDF
  from another site with the user's logins, by redirecting one of its own links. The file goes
  only to the user's own library; the title check makes a wrong file unlikely, not impossible.
  Publishers redirect to other hosts for real PDFs, so this cannot be blocked without breaking
  the main use.
- Saving a page stores what the browser shows, including anything private on it.

Not verified: PDF download on publisher sites that need a login (only arXiv and PLOS pages were
tried), and the viewer-to-file address rewrites for Wiley and Atypon journals in
`extension/background.js`.

## Conversion

Converters are external commands with a fixed contract:

```
<command> <input-file> <out-dir>
  → writes <out-dir>/content.md and <out-dir>/images/*
  → exit 0 on success; stderr captured into conversion.error on failure
```

Configured in `stacks.toml` (relative paths with a `/` resolve against the library root; `stacks init` copies the adapters into `<library>/converters/`):

```toml
[converters]
pdf = ["converters/mineru.sh"]    # MinerU 4.x `mineru-kit parse -f zip` (local, llama.cpp engine on Apple Silicon)
html = ["converters/defuddle.sh"] # npx defuddle@0.19.6 parse --markdown; also used for arXiv HTML (cleaned up first)
timeout_secs = 3600
```

Converters get `STACKS_SOURCE_URL`, `STACKS_LIBRARY` and `STACKS_CONVERTER` in their environment; stdout/stderr go to `.stacks/logs/<key>.<converter>.log`. Selection order per item: structured source (arXiv HTML) → primary original (pdf/html); if one fails the next is tried. MinerU itself is pinned in `tools/mineru/` (uv project + `uv.lock`); the adapter runs it via `uv run --project $STACKS_MINERU_PROJECT --frozen` (set by the flake dev shell), or a binary from `STACKS_MINERU`.

arXiv HTML pre-processing (Rust, before the converter): `<object data=…svg>` figures → `<img>`, links and `<math alttext>` inside headings unwrapped (extractors drop them), abstract heading promoted from h6 to h2.

Post-processing in Rust (converter-agnostic): copy/download every referenced image into `images/` and rewrite links (relative links resolve against the source URL), restore a `# Title` heading if the extractor dropped it, prepend a small TOML (`+++`) frontmatter (citekey, title, authors, year, source) so `content.md` is self-describing when read standalone, compute outline + token counts for the index.

Worker: `stacks worker` converts items serially (GPU-bound), oldest `pending` first; one worker at a time holds `.stacks/worker.lock`. `add`, `attach`, `reconvert` and `reindex` spawn a detached worker (`--exit-when-idle`) if none is running. A worker that finds items still `running` at startup requeues them (the previous worker crashed). A reconvert requested while an item is converting leaves it `pending`, so it is converted again. `stacks jobs` lists pending, running and failed items. Losing the DB is safe: the queue lives in `meta.toml`, and `reindex` requeues items marked `done` whose `content.md` is missing.

## Index (SQLite, `.stacks/index.sqlite`)

A disposable cache; a schema version mismatch drops and rebuilds it.

- `items` (id, kind, title, norm_title, year, authors, added, status, needs_review, stamp)
- `ids` (item_id, scheme, value) — `doi`, `arxiv`, `url` (web items, normalized), `sha256` (stored files): dedup and key lookup
- `tags` (item_id, tag) — prefix queries for hierarchy
- `fts` FTS5 over title, authors, abstract, tags, notes, content

Outlines are computed from `content.md` on demand (cheap), not stored.

Freshness: every command does a cheap mtime scan of `items/*/{meta.toml,notes.md,content.md}` and reindexes changed items. `stacks reindex` rebuilds from scratch.

## Web UI (`stacks serve`)

`src/web.rs` serves three embedded files (`assets/web/{index.html,app.js,style.css}`; set
`STACKS_WEB_DIR` to serve them from disk while developing) and a JSON API. `tiny_http` with a few
worker threads, each with its own `Library` handle; each syncs the index from disk at most every
2 s, so edits by the CLI or agents show up without a restart.

| Route | |
|---|---|
| `GET /api/home` | reading, to-read, collections (with counts and up to 3 covers), all tags |
| `GET /api/search?q=` | free text + inline `#tags`; per item up to 3 passages with their section |
| `GET /api/items/<key>` | details: CSL fields, abstract, notes (raw + HTML), cover, files |
| `GET /api/items/<key>/content` | `content.md` as sanitized HTML + outline |
| `POST /api/items/<key>/{status,tags,notes}` | edits; each returns the new details |
| `POST /api/capture` | the browser button: `{url, html?, pdf?, tags?}` (`html` = the rendered page, `pdf` = base64) → `{result, item}`; `result` is what `stacks add` prints |
| `POST /api/items/<key>/pdf` | `{pdf, source?, force?}`: store a PDF in an item; 409 if its first pages do not show the item's title (unless `force`) |
| `POST /api/items/<key>/remove` | move the item to the trash (the popup's undo) |
| `GET /api/waiting` | papers with no stored file, each with the address to get the PDF from |
| `GET /files/<key>/<path>` | a file in the item folder (images, the original) |

- **Home** is driven by tags: `status/reading`, `status/to-read`, and collections = tags under
  `[web] collections` (default `collection`), nested by `/`.
- **Cover**: `[stacks] cover` in `meta.toml` (an item-relative image path), chosen by an agent
  (`stacks set <key> cover <path>`; `show` lists `figures` with captions; `list --no-cover`
  finds items without one). Unset falls back to the first figure in `content.md`. The index
  stores the effective cover, the venue and the abstract's first sentence so lists need no
  file reads.
- **Search** is FTS5 with the last word as a prefix while typing. Passages are cut in Rust from
  the abstract, notes and `content.md` around the query terms (preferring spots where several
  terms are close together) and labelled with their outline section; the FTS snippet is the
  fallback for stem-only matches. A passage links to the reader at that section.
- **Reader**: `content.md` rendered with `pulldown-cmark`, sanitized with `ammonia` (converted
  web pages are untrusted), headings get `id="s<outline ordinal>"`, math is typeset in the
  browser with KaTeX.
- **Safety without a login**: binds to 127.0.0.1 unless configured; writes must be
  `application/json` posts (so other sites cannot forge them without a CORS preflight, which is
  not answered); file paths are confined to the item folder; saved HTML and SVG are served with
  `Content-Security-Policy: sandbox`.
- Not in the UI (CLI only): editing metadata, choosing the cover. Items are added by the
  browser button through the API; the page itself has no add or drop control yet.

## CLI surface

Output is JSON, except `read`, `note`, `path`, `export` and `guide`, which print text. Errors are JSON on stderr (`{"error": {"code": ..., "message": ...}}`) with exit codes 2 invalid_input, 3 not_found, 4 conflict, 5 not_ready, 1 otherwise.

```
stacks init [path]
stacks add <doi|arxiv|url|file> [--tag t]... [--wait [--timeout s]] [--no-convert] [--key k] [--file f]
stacks attach <key> <file|url> [--label l] [--primary] [--wait]
stacks search [query] [--tag t] [--not-tag t] [--kind k] [--year 2020..2024] [--status s] [--needs-review] [--no-cover] [--waiting] [--raw] [--limit n]
stacks list   (search with no query)
stacks show <key>                         # metadata, tags, files, conversion status, outline w/ token counts
stacks read <key> [--section 3.2|#5|Heading]... [--heading text] [--range a..b] [--lines a..b] [--frontmatter]
stacks path <key> [dir|content|original|notes|meta]
stacks tag add|rm <key> <tag>...  /  stacks tags [--prefix p]   # list tags w/ counts
stacks note <key> [--append text | --set text]   # '-' reads stdin
stacks set <key> <field> <value> | --unset
stacks rename <key> <new-key>
stacks rm <key>...                        # move to .stacks/trash
stacks export [keys...] [--tag t] [--kind k] [--format bibtex|csl-json] [-o file]
stacks jobs / stacks worker [--exit-when-idle] / stacks reconvert <keys|--all|--failed> [--wait]
stacks reindex / stacks doctor / stacks guide
stacks serve [--bind addr]                # web UI; default [web] bind = 127.0.0.1:7878
stacks extension [--dir d] [--browser b] [--no-open]   # write the Chrome button to a folder, open chrome://extensions
```

Agent docs: ship `AGENTS.md` / a Claude Code skill describing common workflows (add → wait → read outline → read sections → write notes → tag).

## Code structure

One crate, `stacks` (library + binary):
- `library` (folders, sync), `meta` (meta.toml), `index` (SQLite + FTS5), `citekey`, `ident` (DOI/arXiv/URL parsing), `outline`.
- `remote` (HTTP, DOI/Crossref/arXiv/Semantic Scholar/Unpaywall, local PDF identification), `page` (HTML metadata, web/post classification, monolith snapshots), `ingest` (add/attach, dedup).
- `convert` (converter runner, arXiv HTML cleanup, image localization), `worker` (queue, lock, wait).
- `ops` (show/read/tag/note/set/rename/rm/reconvert/reindex/doctor), `export` (BibTeX, CSL-JSON), `main.rs` (clap CLI).
- `converters/` — adapter scripts for MinerU and Defuddle.
- `extension/` — the Chrome button: `background.js` (the save), `popup.*` (the result, status, tags, waiting list), `api.js` (talking to `stacks serve`). `src/extension.rs` embeds these files and installs them (`stacks extension`).

## Milestones

1. **M0 skeleton** — workspace, `init`, config, `meta.toml` model, citekey generation, atomic writes.
2. **M1 core loop** — `add <local pdf>` with manual/guessed metadata, index + FTS, `search/list/show/tag/note/set/rm/path`, `--json`.
3. **M2 resolvers** — DOI/Crossref, arXiv, URL metadata, local-PDF identifier sniffing, dedup + versions, `attach`.
4. **M3 conversion** — job queue + worker, MinerU adapter, arXiv HTML path, post-processing, outline + `read --section`, `reconvert`, `doctor`.
5. **M4 web items** — `monolith` snapshot, Defuddle adapter, saved-HTML ingest for login-walled pages.
6. **M5 output** — `export` BibTeX/CSL-JSON, `rename`, agent skill/AGENTS.md.

Later: MCP server, PDF drop on the web page, DOI field for guessed items, embeddings/semantic search, VLM figure descriptions, Zotero/BibTeX import.

## Implementation status (2026-11-15)

M0–M5 are implemented on branch `stacks-core`. 2026-11-16: simplified rewrite (single crate, JSON-only output, `meta.toml` as the conversion queue, one DOI field, merged HTML metadata parser).

- Tested on 5 local PDFs (DOI sniffing ×3 verified against page text, Crossref bibliographic search ×1 preferring the original over a reprint, arXiv-id sniffing ×1) and arXiv 2610.29162 (arXiv HTML → markdown with 9 SVG figures in ~2s).
- MinerU 4.2 on Apple Silicon: ~3s/page for a born-digital 14-page article (25 images extracted); ~5s/page for a 27-page scanned 1992 article (OCR, clean nested outline).
- Identifier sniffing needs poppler (`pdftotext`/`pdfinfo`); without it, local PDFs get guessed metadata (`needs_review = true`).
- `stacks read`/`show`/`--key` arguments accept citekeys, unique citekey prefixes, DOIs and arXiv ids.
- Web items (M4): a URL without scholarly metadata becomes `kind = "web"` (or `"post"` for social hosts / schema.org posting types). Metadata comes from JSON-LD, then OpenGraph/meta tags, `<time datetime>` and date-shaped URL paths. CSL types are `webpage`, `post-weblog`, `article-newspaper` or `post`, and `accessed` is recorded.
  - The original is a monolith snapshot of the fetched HTML (`-j -M`: no scripts, deterministic, so re-snapshots of an unchanged page dedup by sha256).
  - Saved HTML (`add page.html`, or `add <url> --file page.html`, which never fetches the URL) is run through monolith to inline local assets, unless it already is a SingleFile/monolith file. Its URL comes from the canonical link or the "saved from" header.
  - Dedup uses the normalized URL: https, no www/fragment/tracking params, twitter.com → x.com. Re-adding a URL reports `exists`; `attach <key> <url>` stores a fresh snapshot.
  - Post-processing extracts `data:` URI images into `images/`. When Defuddle finds no body (JS shells such as Bluesky), `content.md` falls back to the page metadata (for posts, the post text), with converter `page-meta`.
  - Tested live: a blog post (3–4 images, 23-section outline, ~6s), a Wikipedia article (16 sections) and a Bluesky post (metadata fallback).
- Output (M5): `export` writes BibTeX (biblatex-friendly `eprint`/`urldate`, LaTeX escaping, acronym protection) or CSL-JSON for all items, keys, or `--tag`/`--kind` filters. `rename` moves the folder and updates the `content.md` frontmatter and the index; it refuses while the item is converting. The agent guide is `skills/stacks/AGENTS.md`, also a Claude Code skill (`SKILL.md`), installed into new libraries and printed by `stacks guide`.

## Open questions / risks

- MinerU on Apple Silicon: works locally via its llama.cpp engine (first run downloads models). MinerU 4 also has a `--remote` mode that uploads to mineru.net — the adapter never passes it; the converter contract lets us swap to e.g. a llama.cpp/MLX-served PaddleOCR-VL/GLM-OCR script without touching the core.
- arXiv HTML coverage is incomplete (LaTeXML failures) — fallback to PDF must be robust.
- Unpaywall requires an email parameter; make it opt-in config, never default to the user's address.
- Social media pages are often login-walled or JS-rendered; v1 relies on user-saved HTML.
- ~~YAML crate~~ — resolved: metadata is TOML (`toml` to read, `toml_edit` to write readable files).
