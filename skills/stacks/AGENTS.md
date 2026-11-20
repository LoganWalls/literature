# Using the stacks library (guide for agents)

`stacks` is a local literature library: papers and web pages (including social posts), each
stored as a folder under `items/<citekey>/`. The CLI is the interface; `stacks <command> --help`
lists every flag. Commands print JSON on stdout, except `read`, `note`, `export` and `guide`,
which print text. Errors are printed to stderr as `{"error": {"code", "message"}}`, with a
non-zero exit code:

| exit code | error code |
|---|---|
| 2 | `invalid_input` (also wrong command-line arguments) |
| 3 | `not_found` |
| 4 | `conflict` |
| 5 | `not_ready` |
| 1 | anything else, and a conversion that failed while you waited with `--wait` |

The library is found from `--library`, then `$STACKS_LIBRARY`, then an enclosing library folder,
then `~/Stacks`. If a line `{"warning": ...}` appears on stderr, an item's `meta.toml` could not
be read; tell the user (`stacks doctor` lists all problems).

## Typical workflow

```sh
stacks add 10.1371/journal.pone.0123456 --tag project/thesis --wait   # DOI
stacks add 2610.29162 --wait                                           # arXiv id or URL
stacks add pmid:31452104                                               # PubMed id or address
stacks add 978-0-262-03561-3                                           # book by ISBN
stacks add https://example.com/blog/post --tag topic/ai                 # web page (snapshot)
stacks add ~/Downloads/paper.pdf                                        # local PDF (identifiers sniffed)
stacks show <key>                     # metadata, files, outline with token counts per section
stacks read <key> --section 3.2       # read only what you need
stacks note <key> --append "- key claim: ..."
stacks tag add <key> status/read
```

- **Read the outline before reading the content.** `stacks show <key>` lists each section with
  its number, its outline position (`#5`) and an approximate token count. Read selectively:
  - `stacks read <key> --section 2.1` (or `--section '#5'`, or `--section method`: the exact
    heading, else the first heading containing the text; repeat or comma-separate for several)
  - `stacks read <key> --range 3..6` (outline positions 3 to 6 as one piece)
  - `stacks read <key> --lines 1..80` (lines of `content.md`)
  - `stacks read <key>` prints the whole document (`--frontmatter` adds the metadata header).
- **Conversion is asynchronous.** `add` returns quickly and a background worker writes
  `content.md`. `--wait` blocks until it finishes (`--timeout <seconds>` to give up) and exits
  with 1 if it failed; `attach` and `reconvert` take the same flags.
  - `read` returns `not_ready` (exit 5) until the conversion is done.
  - `stacks list --status pending --status running --status failed` shows the queue.
  - A failed item's error is `conversion.error` in `stacks show <key>`. Retry with
    `stacks reconvert <key>` (or `stacks reconvert --failed`).
- **Keys.** Citekeys look like `vaswani2017attention`. Commands also accept a unique prefix, a
  DOI, an arXiv id, a PubMed id (`pmid:<n>`) or an ISBN in place of the key.
- **Duplicates are detected on add**, by DOI, arXiv id, PubMed id, ISBN, normalized title and year, the file
  itself, or (for web pages) normalized URL. A match reports `exists`, or `merged` when the new
  file was stored as another version of the existing item.
- **Guessed metadata.** `needs_review: true` means the metadata was guessed, for example from a
  PDF with no identifier. Check it with `stacks show` and fix it:
  - `stacks set <key> title "..."`
  - `stacks set <key> author "Family, Given; Family2, Given2"`
  - `stacks set <key> issued 2019-05`
  - `stacks set <key> needs_review false`

## Papers waiting for their PDF

An item is only useful with its full text. `add` prints `"waiting": true` when a paper was
created without a file: stacks found no open-access PDF, or the publisher blocked the download
(paywall, bot check). Do not try to get around that. Instead:

- Tell the user the paper is waiting and give them its link (`csl.URL`, or
  `https://doi.org/<csl.DOI>`, from `stacks show <key>`). When they open it in Chrome and click
  the Stacks button, the browser downloads the PDF with their logins and the item is completed.
- If the user gives you the PDF, `stacks add <file>` finds the waiting item by DOI, arXiv id or
  title and stores the file in it (`"status": "merged"`). If it creates a second item instead
  (the PDF had no identifier), remove that one with `stacks rm` and run
  `stacks attach <key> <file>`.
- `stacks list --waiting` lists every paper still waiting.

## Cover figures

The web page (`stacks serve`) shows one figure per item as its cover. Choose it once an item has
converted: pick the figure most central to the paper's main idea or finding (the model diagram,
the key result plot), not simply the first one.

```sh
stacks list --no-cover                # items that still need a cover chosen
stacks show <key>                     # "figures": each image's path, caption and section; "dir"
stacks set <key> cover images/fig3.png
```

Judge from the captions and the sections the figures are in, and look at the image files (under
`dir` from `stacks show`) when captions are not enough. Items without a chosen cover show their
first figure. If no figure represents the item, leave the cover unset.

## Web pages and social posts

- `stacks add <url>` on a page that is not a paper creates a `web` item. The original is a
  single-file HTML snapshot (`original.html`) with images inlined; `content.md` is extracted from
  it.
- Pages behind a login (and most social media) don't fetch properly. Ask the user to click the
  Stacks button in Chrome on that page, or to save the page from their browser (SingleFile, or
  "Save Page As… → complete") and then run one of:
  - `stacks add <url> --file saved.html` (the URL identifies the item; metadata is read from the file)
  - `stacks add saved.html` (the URL is taken from the file's canonical link or "saved from" header)
- `stacks attach <key> <url>` stores a fresh snapshot of a page that has changed.
- Filter by kind: `stacks list --kind web` or `--kind paper`.

## Finding things

```sh
stacks search loss aversion --tag project/thesis --year 2015..2020
stacks search 'trans*' --raw          # raw FTS5 syntax: OR, NEAR, "phrases", prefix*
stacks list --tag status/to-read      # a tag also matches its children
stacks list --needs-review
stacks tags --prefix project
```

Search covers title, authors, abstract, tags, notes and the converted full text.

## Conventions

- **Tags** use `/` for hierarchy and contain no spaces or commas.
  - Reading status: `status/to-read`, `status/reading`, `status/read`
  - Collections shown on the web page's home screen: `collection/<name>/...` (the prefix is
    `[web] collections` in `stacks.toml`)
  - Projects: `project/<name>/...`; topics: `topic/...`
- **Notes** live in `notes.md`, one free-form markdown file per item. Prefer `--append` so you
  don't overwrite the user's notes. `--set -` replaces the whole file from stdin.
- **Don't edit `content.md` by hand.** It is generated and `stacks reconvert` overwrites it.
  You may edit `meta.toml` and `notes.md` directly; the index picks up the changes.
- **Removing items.** `stacks rm <key>` moves the item to `.stacks/trash/`; it does not delete it.

## Citations

```sh
stacks export --tag project/thesis -o refs.bib       # BibTeX (citekeys = item keys)
stacks export key1 key2 --format csl-json            # CSL-JSON (pandoc --citeproc, Zotero)
stacks rename <key> <new-key>                        # change a citekey (renames the folder)
```

## Files

`stacks show <key>` gives the item's folder (`dir`) and its stored files (`files`; the original
has `"role": "primary"`). An item folder contains:

| file | contents |
|---|---|
| `meta.toml` | CSL fields, plus `[stacks]` for tags, files and conversion status |
| `original.pdf` / `original.html` | the original document |
| `versions/` | other versions of the document |
| `source/` | structured sources, e.g. arXiv HTML |
| `content.md` | the converted markdown, with TOML frontmatter |
| `images/` | images referenced from `content.md` |
| `notes.md` | notes |

## Maintenance

- `stacks doctor` checks converters, tools and library consistency.
- `stacks reindex` rebuilds the SQLite index from the item folders.
- `stacks worker` runs the conversion worker in the foreground (it normally starts by itself).
- `stacks serve` runs the web page for the user (default http://127.0.0.1:7878).
