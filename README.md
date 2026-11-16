# stacks

A local, single-user literature library. Papers, web pages and social posts live in plain folders; a SQLite index makes them searchable; an agent-friendly CLI (JSON output) is the main interface. See [docs/DESIGN.md](docs/DESIGN.md).

## Setup

```bash
nix develop                         # Rust, poppler, Node, uv, monolith; sets STACKS_MINERU_PROJECT
cargo install --path .
uv sync --project tools/mineru      # optional: otherwise done on the first PDF conversion
stacks init ~/Stacks && export STACKS_LIBRARY=~/Stacks
stacks doctor
```

MinerU (PDF -> markdown) is pinned in `tools/mineru` (a uv project with a lockfile) and runs locally; its first run downloads models into the Hugging Face cache. Outside the dev shell, export `STACKS_MINERU_PROJECT=<this repo>/tools/mineru` (and have `uv` on PATH), or point `STACKS_MINERU` at a `mineru-kit` binary. Node.js (`npx`) is needed for the HTML converter (Defuddle), and [monolith](https://github.com/Y2Z/monolith) for single-file web snapshots (without it, raw HTML is stored and images stay remote).

## Usage

```bash
stacks add https://arxiv.org/abs/2610.29162 -t status/to-read --wait
stacks add paper.pdf -t project/thesis      # DOI/arXiv id sniffed from the PDF, else Crossref search
stacks add 10.1007/BF00122574 --file saved.pdf
stacks search "loss aversion" -t project --year 2015..
stacks show clark2026why                    # metadata + outline with token counts
stacks read clark2026why --section 3.1      # or --heading Method, --range 4..6
stacks note clark2026why --append "..."
stacks tag add clark2026why status/read && stacks tag rm clark2026why status/to-read
stacks add https://example.com/some/post -t topic/ai     # web page: monolith snapshot + Defuddle
stacks add https://x.com/user/status/1 --file saved.html # login-walled page saved from the browser
stacks export -t project/thesis -o refs.bib              # or --format csl-json
stacks rename clark2026why clark2026ai
stacks jobs                                 # pending/running/failed conversions
stacks reconvert --failed / stacks reindex
```

Each item: `items/<citekey>/{meta.toml, original.pdf|original.html, source/, content.md, images/, notes.md, versions/}`.

## Agents

[skills/stacks/AGENTS.md](skills/stacks/AGENTS.md) is the agent guide (workflows, conventions, error codes). `stacks init` copies it into the library root, and `stacks guide` prints it. For Claude Code, install the skill with `cp -r skills/stacks ~/.claude/skills/`.

## Development

```bash
cargo test        # offline; integration tests use a fake converter
cargo clippy --all-targets
```
