---
name: stacks
description: Use the user's local literature library (the `stacks` CLI) to add papers, web pages and social posts by DOI/arXiv/URL/file; search it; read converted papers section by section; take notes; tag; and export BibTeX/CSL-JSON. Use whenever the user mentions their library, stacks, reading or citing papers they have saved, or asks to save/read a paper or web page.
---

# stacks

The user's literature library is managed by the `stacks` CLI. Commands print JSON (`read`, `note`,
`path`, `export` and `guide` print text); errors are JSON on stderr with a non-zero exit code.

Before working with it, read the full guide in [AGENTS.md](AGENTS.md) in this folder. `stacks guide`
prints the same text.

Core loop:

1. `stacks search <terms>` or `stacks add <doi|arxiv|url|file> --wait`
2. `stacks show <key>` to see the outline with per-section token counts
3. `stacks read <key> --section <n>` to read only the sections you need
4. `stacks note <key> --append "..."` to record findings, and `stacks tag add <key> status/read`
5. `stacks export --tag <t> -o refs.bib` for citations

Rules:

- Never edit `content.md` by hand; it is regenerated.
- Prefer `note --append` over `note --set`, so the user's notes are not overwritten.
- For login-walled pages, ask the user to save the HTML, then run `stacks add <url> --file page.html`.
