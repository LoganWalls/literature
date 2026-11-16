# stacks — design

A local, single-user literature manager. Primarily academic papers, plus small amounts of blogs and social media. Agents are the primary interface (via CLI); a web UI comes later.

## Decisions

| Area | Decision |
|---|---|
| Language | Rust core (single `stacks` binary). Document conversion via **external commands** (MinerU for PDF, Defuddle for HTML), so heavy Python/Node deps stay out of the core. |
| Source of truth | **Folders on disk.** One folder per item. SQLite is a rebuildable index/cache. |
| Agent interface | **CLI first** (`--json` everywhere). MCP server later as a thin wrapper over the core library. |
| Network | Fetch freely (Crossref, arXiv, Semantic Scholar, DOI resolution, page downloads). All processing local. |
| Converted text | Prefer structured sources (arXiv HTML) over PDF OCR; fall back to PDF converter. |
| IDs | **Citekeys** (`vaswani2017attention`) = folder names. Renameable via command. |
| Metadata | One `meta.toml` per item: CSL-JSON field names + a `[stacks]` table for app fields. BibTeX/CSL-JSON are exports. |
| Tags | Hierarchical strings with `/` namespaces (`status/to-read`, `project/thesis/ch2`). Prefix match = nested collections. Reading status is a convention, not a special field. |
| Notes | One free-form `notes.md` per item. |
| Duplicates | Detect on add (DOI, arXiv ID, normalized title+year) and merge: new file becomes an additional version of the existing item. |
| Processing | `add` is fast; conversion runs in a background job queue (SQLite) processed by a worker. |
| Web capture | Single-file HTML snapshot (`monolith`) for public pages; ingest of user-saved HTML for login-walled pages. Later: fork of Obsidian Web Clipper posting to `stacks serve`. |
| Search | SQLite FTS5 in v1. Schema leaves room for local embeddings (sqlite-vec) later. |
| Reading | `show` gives metadata + heading outline with token counts; `read` returns whole doc or chosen sections. |
| Library | One library root, git-friendly (text files diff cleanly, index gitignored). Git is user-managed. |
| Import | None in v1. |
| Web UI | Undecided; keep core as a library crate with a clean API. |

## Library layout

```
~/Stacks/                         # library root (configurable; STACKS_LIBRARY env / --library)
  stacks.toml                     # library config: converters, network settings, citekey format
  .gitignore                      # ignores .stacks/
  .stacks/
    index.sqlite                  # items, tags, files, FTS, jobs — rebuildable via `stacks reindex`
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
# CSL-JSON field names
type = "article-journal"         # CSL type: article-journal, paper-conference, report, post-weblog, post, webpage, ...
title = "Attention Is All You Need"
author = [
  { family = "Vaswani", given = "Ashish" },
  { family = "Shazeer", given = "Noam" },
]
issued = { date-parts = [[2017, 6, 12]] }
container-title = "Advances in Neural Information Processing Systems"
DOI = "10.48550/arxiv.1706.03762"
URL = "https://arxiv.org/abs/1706.03762"
abstract = "..."
# any other CSL field added by hand is preserved

[stacks]
id = "vaswani2017attention"
kind = "paper"                   # paper | web | post (social) | other
tags = ["status/to-read", "project/thesis/ch2"]
added = "2026-11-15T10:12:00Z"
source = "https://arxiv.org/abs/1706.03762"   # what was passed to `add`
needs_review = false             # true when metadata was guessed (e.g. local PDF with no identifier)

[stacks.identifiers]
arxiv = "1706.03762"
doi = "10.5555/..."              # published DOI, when different from the arXiv DOI

[stacks.conversion]
status = "done"                  # none | pending | running | done | failed
from = "source/arxiv.html"       # which input produced content.md
converter = "arxiv-html"
at = "2026-11-15T10:13:40Z"
# error = "..."                  # last failure (tail of converter log)

[[stacks.files]]
path = "original.pdf"
role = "primary"                 # primary | version | source | attachment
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
6. **Write item folder**, update index, **enqueue convert job**, ensure a worker is running. Return the citekey (`--json`: full record).

Flags: `--tag`, `--no-convert`, `--wait` (block until converted), `--key` (override citekey), `--file` (attach a user-saved HTML/PDF to a URL/DOI).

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
pdf = ["converters/mineru.sh"]          # MinerU 4.x `mineru-kit parse -f zip` (local, llama.cpp engine on Apple Silicon)
html = ["converters/defuddle.sh"]       # npx defuddle@0.19.6 parse --markdown
arxiv-html = ["converters/defuddle.sh"] # same tool; stacks pre-processes the LaTeXML HTML first
timeout_secs = 3600
```

Converters get `STACKS_SOURCE_URL`, `STACKS_LIBRARY` and `STACKS_CONVERTER` in their environment; stdout/stderr go to `.stacks/logs/<key>.<converter>.log`. Selection order per item: structured source (arXiv HTML) → primary original (pdf/html); if one fails the next is tried. MinerU itself is pinned in `tools/mineru/` (uv project + `uv.lock`); the adapter runs it via `uv run --project $STACKS_MINERU_PROJECT --frozen` (set by the flake dev shell), or a binary from `STACKS_MINERU`.

arXiv HTML pre-processing (Rust, before the converter): `<object data=…svg>` figures → `<img>`, links and `<math alttext>` inside headings unwrapped (extractors drop them), abstract heading promoted from h6 to h2.

Post-processing in Rust (converter-agnostic): copy/download every referenced image into `images/` and rewrite links (relative links resolve against the source URL), restore a `# Title` heading if the extractor dropped it, prepend a small TOML (`+++`) frontmatter (citekey, title, authors, year, source) so `content.md` is self-describing when read standalone, compute outline + token counts for the index.

Worker: `stacks worker` processes jobs serially (GPU-bound). `add` spawns a detached worker if none holds the lock. `stacks jobs` shows queue/failures; `stacks reconvert <key|--all|--failed>` re-enqueues. Losing the DB is safe: `reindex` re-enqueues items whose `content.md` is missing.

## Index (SQLite, `.stacks/index.sqlite`)

- `items` (id, kind, type, title, year, container, doi, arxiv, url, added, conversion_status, needs_review, paths, mtimes)
- `authors` (item_id, pos, family, given)
- `tags` (item_id, tag) — prefix queries for hierarchy
- `files` (item_id, path, role, sha256, label)
- `sections` (item_id, ord, level, heading, start, end, tokens) — for outline/section reads
- `fts` FTS5 over title, authors, abstract, content, notes
- `jobs` (id, item_id, kind, status, attempts, error, timestamps)

Freshness: every command does a cheap mtime scan of `items/*/{meta.toml,notes.md,content.md}` and reindexes changed items. `stacks reindex` rebuilds from scratch.

## CLI surface (all commands support `--json`)

```
stacks init [path]
stacks add <doi|arxiv|url|file> [--tag t]... [--wait] [--no-convert] [--key k]
stacks attach <key> <file|url> [--label l] [--primary]
stacks search [query] [--tag t] [--kind k] [--year 2020..2024] [--limit n]
stacks list   (alias of search with no query)
stacks show <key>                         # metadata, tags, files, conversion status, outline w/ token counts
stacks read <key> [--section "3.2" | --heading "Method"] [--range a..b]
stacks path <key> [content|original|notes|dir]
stacks tag add|rm <key> <tag>...  /  stacks tags [--prefix p]   # list tags w/ counts
stacks note <key> [--append "text" | --edit]      # print or modify notes.md
stacks set <key> <field> <value>          # edit metadata fields safely
stacks rename <key> <new-key>
stacks rm <key>                           # move to .stacks/trash
stacks export [--tag t] [--format bibtex|csl-json] [keys...]
stacks jobs / stacks worker / stacks reconvert
stacks reindex / stacks doctor            # doctor: check converters, config, orphan files
```

Errors are structured in `--json` mode (`{"error": {"code": ..., "message": ...}}`) with non-zero exit codes.

Agent docs: ship `AGENTS.md` / a Claude Code skill describing common workflows (add → wait → read outline → read sections → write notes → tag).

## Code structure

Cargo workspace:
- `crates/stacks-core` — library: config, library/item model, meta.toml (serde + toml_edit), citekeys, index (rusqlite, bundled, FTS5), resolvers (reqwest), dedup, jobs, converter runner, outline/sections.
- `crates/stacks-cli` — `stacks` binary (clap).
- later: `stacks-mcp`, `stacks-web` (or `stacks serve` subcommand).
- `converters/` — adapter scripts for MinerU, Defuddle, arXiv HTML.

## Milestones

1. **M0 skeleton** — workspace, `init`, config, `meta.toml` model, citekey generation, atomic writes.
2. **M1 core loop** — `add <local pdf>` with manual/guessed metadata, index + FTS, `search/list/show/tag/note/set/rm/path`, `--json`.
3. **M2 resolvers** — DOI/Crossref, arXiv, URL metadata, local-PDF identifier sniffing, dedup + versions, `attach`.
4. **M3 conversion** — job queue + worker, MinerU adapter, arXiv HTML path, post-processing, outline + `read --section`, `reconvert`, `doctor`.
5. **M4 web items** — `monolith` snapshot, Defuddle adapter, saved-HTML ingest for login-walled pages.
6. **M5 output** — `export` BibTeX/CSL-JSON, `rename`, agent skill/AGENTS.md.

Later: MCP server, web UI (+ clipper ingest endpoint and clipper fork), embeddings/semantic search, VLM figure descriptions, Zotero/BibTeX import.

## Implementation status (2026-11-15)

M0–M5 are implemented on branch `stacks-core`.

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
- Output (M5): `export` writes BibTeX (biblatex-friendly `eprint`/`urldate`, LaTeX escaping, acronym protection) or CSL-JSON for all items, keys, or `--tag`/`--kind` filters. `rename` moves the folder and updates meta, `content.md` frontmatter, the index and job records; it refuses while the item is converting. The agent guide is `skills/stacks/AGENTS.md`, also a Claude Code skill (`SKILL.md`), installed into new libraries and printed by `stacks guide`.

## Open questions / risks

- MinerU on Apple Silicon: works locally via its llama.cpp engine (first run downloads models). MinerU 4 also has a `--remote` mode that uploads to mineru.net — the adapter never passes it; the converter contract lets us swap to e.g. a llama.cpp/MLX-served PaddleOCR-VL/GLM-OCR script without touching the core.
- arXiv HTML coverage is incomplete (LaTeXML failures) — fallback to PDF must be robust.
- Unpaywall requires an email parameter; make it opt-in config, never default to the user's address.
- Social media pages are often login-walled or JS-rendered; v1 relies on user-saved HTML.
- ~~YAML crate~~ — resolved: metadata is TOML (`toml` to read, `toml_edit` to write readable files).
