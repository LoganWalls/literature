# stacks

A local, single-user literature library. Papers (and later web pages) live in plain folders; a SQLite index makes them searchable; an agent-friendly CLI (`--json` everywhere) is the main interface. See [docs/DESIGN.md](docs/DESIGN.md).

## Setup

```bash
nix develop                         # Rust, poppler, Node, uv; sets STACKS_MINERU_PROJECT
cargo install --path crates/stacks-cli
uv sync --project tools/mineru      # optional: otherwise done on the first PDF conversion
stacks init ~/Stacks && export STACKS_LIBRARY=~/Stacks
stacks doctor
```

MinerU (PDF -> markdown) is pinned in `tools/mineru` (a uv project with a lockfile) and runs locally; its first run downloads models into the Hugging Face cache. Outside the dev shell, export `STACKS_MINERU_PROJECT=<this repo>/tools/mineru` (and have `uv` on PATH), or point `STACKS_MINERU` at a `mineru-kit` binary. Node.js (`npx`) is needed for the HTML converter (Defuddle).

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
stacks jobs / stacks reconvert --failed / stacks reindex
```

Each item: `items/<citekey>/{meta.toml, original.pdf, source/, content.md, images/, notes.md, versions/}`.

## Development

```bash
cargo test        # offline; integration tests use a fake converter
cargo clippy --all-targets
```
