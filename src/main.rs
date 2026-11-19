use clap::{Args, Parser, Subcommand};
use serde_json::{json, Value as Json};
use stacks::index::Query;
use stacks::ingest::{self, AddOptions};
use stacks::library::{AGENTS_MD, CONTENT, META, NOTES};
use stacks::ops::{self, ReadOpts};
use stacks::{export, extension, worker, Library, Result};
use std::io::Read as _;
use std::path::PathBuf;
use std::time::Duration;

/// stacks — a local literature library for agents and humans.
///
/// Items live in folders (items/<citekey>/ with meta.toml, original.pdf, content.md, notes.md);
/// a SQLite index under .stacks/ powers search. Commands print JSON, except read, note, path,
/// export and guide, which print text. Errors are JSON on stderr: {"error": {"code", "message"}}.
#[derive(Parser)]
#[command(name = "stacks", version, max_term_width = 100)]
struct Cli {
    /// Library root (default: $STACKS_LIBRARY, an enclosing library, or ~/Stacks)
    #[arg(long, global = true)]
    library: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a new library
    Init { path: Option<PathBuf> },
    /// Add a paper (DOI, arXiv id/URL, paper URL, local PDF) or a web page / post (URL, saved HTML)
    Add(AddArgs),
    /// Store a file (or a fresh download of a URL) in an item, as a version or the primary original
    Attach {
        key: String,
        file_or_url: String,
        #[arg(long)]
        label: Option<String>,
        /// Make this the primary original (the old one becomes a version)
        #[arg(long)]
        primary: bool,
        /// Wait for reconversion to finish
        #[arg(long)]
        wait: bool,
    },
    /// Full-text search (title, authors, abstract, tags, notes, content) with filters
    Search(SearchArgs),
    /// List items (search without a query)
    List(SearchArgs),
    /// Metadata, files, conversion status and the section outline with token counts
    Show { key: String },
    /// Print content.md, or selected sections of it
    Read(ReadArgs),
    /// Print a path: dir | content | original | notes | meta
    Path {
        key: String,
        #[arg(default_value = "dir")]
        what: String,
    },
    /// Add or remove tags (hierarchical with '/', e.g. status/to-read)
    Tag {
        #[command(subcommand)]
        op: TagOp,
    },
    /// List tags with counts
    Tags {
        #[arg(long)]
        prefix: Option<String>,
    },
    /// Print notes.md, or modify it
    Note {
        key: String,
        /// Append a paragraph ('-' reads stdin)
        #[arg(long, conflicts_with = "set")]
        append: Option<String>,
        /// Replace the notes entirely ('-' reads stdin)
        #[arg(long)]
        set: Option<String>,
    },
    /// Set a metadata field: title, author ("Family, Given; ..."), issued (YYYY[-MM[-DD]]),
    /// container-title, DOI, type, kind, needs_review, arxiv, cover (a figure path from `show`),
    /// or any other CSL field
    Set {
        key: String,
        field: String,
        #[arg(required_unless_present = "unset")]
        value: Option<String>,
        /// Remove the field instead
        #[arg(long, conflicts_with = "value")]
        unset: bool,
    },
    /// Move items to .stacks/trash
    Rm {
        #[arg(required = true)]
        keys: Vec<String>,
    },
    /// Change an item's citekey (renames its folder)
    Rename { key: String, new_key: String },
    /// Export citations as BibTeX or CSL-JSON (all items unless keys or filters are given)
    Export {
        keys: Vec<String>,
        /// Only items with this tag or its children (repeatable, AND)
        #[arg(long = "tag", short = 't', conflicts_with = "keys")]
        tags: Vec<String>,
        #[arg(long, conflicts_with = "keys")]
        kind: Option<String>,
        /// bibtex | csl-json
        #[arg(long, short = 'f', default_value = "bibtex")]
        format: String,
        /// Write to a file instead of stdout
        #[arg(long, short = 'o')]
        output: Option<PathBuf>,
    },
    /// Print the agent guide (AGENTS.md): workflows and conventions for using stacks
    Guide,
    /// Show the conversion queue: pending, running and failed items
    Jobs,
    /// Run the conversion worker in the foreground
    Worker {
        /// Exit when the queue is empty
        #[arg(long)]
        exit_when_idle: bool,
    },
    /// Queue items for conversion again
    Reconvert {
        #[arg(required_unless_present_any = ["all", "failed"])]
        keys: Vec<String>,
        #[arg(long, conflicts_with = "keys")]
        all: bool,
        #[arg(long, conflicts_with = "keys")]
        failed: bool,
        #[arg(long)]
        wait: bool,
    },
    /// Rebuild the index from the item folders
    Reindex,
    /// Serve the web UI (no login: bind only to networks you trust)
    Serve {
        /// Address to listen on (default: [web] bind in stacks.toml, 127.0.0.1:7878)
        #[arg(long)]
        bind: Option<String>,
    },
    /// Install the Chrome button: write the extension to a folder and open Chrome's extensions
    /// page (Chrome needs one manual step: drag the folder onto that page)
    Extension {
        /// Folder to write the extension to (default: a per-user data folder)
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Browser to open (macOS: app name such as "Brave Browser"; elsewhere: its command)
        #[arg(long)]
        browser: Option<String>,
        /// Only write the files; open nothing
        #[arg(long)]
        no_open: bool,
    },
    /// Check converters, tools and library consistency
    Doctor,
}

#[derive(Args)]
struct AddArgs {
    input: String,
    /// Tag(s) to apply (repeatable)
    #[arg(long = "tag", short = 't')]
    tags: Vec<String>,
    /// Block until conversion finishes
    #[arg(long)]
    wait: bool,
    /// Max seconds to wait with --wait
    #[arg(long, requires = "wait")]
    timeout: Option<u64>,
    /// Don't convert to markdown
    #[arg(long)]
    no_convert: bool,
    /// Use this citekey instead of the generated one
    #[arg(long)]
    key: Option<String>,
    /// Use this local file as the original: a PDF you downloaded for a DOI, or the HTML of a
    /// login-walled page saved from your browser (metadata is then read from the file)
    #[arg(long)]
    file: Option<PathBuf>,
}

#[derive(Args)]
struct SearchArgs {
    /// Search terms (all must match; append * for prefix)
    query: Vec<String>,
    /// Only items with this tag or its children (repeatable, AND)
    #[arg(long = "tag", short = 't')]
    tags: Vec<String>,
    /// Exclude items with this tag or its children
    #[arg(long = "not-tag")]
    not_tags: Vec<String>,
    /// paper | web | post | other
    #[arg(long)]
    kind: Option<String>,
    /// Year or range: 2020, 2018..2022, 2020.., ..2015
    #[arg(long)]
    year: Option<String>,
    /// Only items whose metadata needs review
    #[arg(long)]
    needs_review: bool,
    /// Only items with no chosen cover figure (see `stacks set <key> cover`)
    #[arg(long)]
    no_cover: bool,
    /// Only papers still waiting for their PDF (items with no stored file)
    #[arg(long)]
    waiting: bool,
    /// Conversion status: none | pending | running | done | failed
    #[arg(long)]
    status: Option<String>,
    /// Treat the query as raw FTS5 syntax (OR, NEAR, "phrases", column filters, ...)
    #[arg(long)]
    raw: bool,
    #[arg(long, short = 'n', default_value_t = 50)]
    limit: usize,
}

#[derive(Args)]
struct ReadArgs {
    key: String,
    /// Section number like 3.2, outline ordinal like #5, or exact heading (repeatable / comma separated)
    #[arg(long, short = 's')]
    section: Vec<String>,
    /// The section whose heading matches this text
    #[arg(long)]
    heading: Option<String>,
    /// Outline ordinal range a..b (from `show`)
    #[arg(long)]
    range: Option<String>,
    /// Line range a..b of content.md
    #[arg(long, conflicts_with_all = ["section", "heading", "range"])]
    lines: Option<String>,
    /// Include the TOML frontmatter
    #[arg(long)]
    frontmatter: bool,
}

#[derive(Subcommand)]
enum TagOp {
    Add { key: String, tags: Vec<String> },
    Rm { key: String, tags: Vec<String> },
}

fn main() {
    if let Err(e) = run(Cli::parse()) {
        eprintln!("{}", json!({ "error": e }));
        std::process::exit(e.code.exit_code());
    }
}

fn print_json(value: impl serde::Serialize) {
    println!("{}", serde_json::to_string_pretty(&value).expect("json"));
}

fn print_text(text: &str) {
    print!("{text}");
    if !text.is_empty() && !text.ends_with('\n') {
        println!();
    }
}

/// "a..b", "a..", "..b" or "a" → (from, to).
fn parse_range(s: &str) -> Result<(Option<usize>, Option<usize>)> {
    let num = |x: &str| match x.trim() {
        "" => Ok(None),
        x => x.parse().map(Some).map_err(|_| {
            stacks::Error::new(
                stacks::Code::InvalidInput,
                format!("bad range '{s}' (use a..b, a.., ..b or a)"),
            )
        }),
    };
    match s.split_once("..") {
        Some((a, b)) => Ok((num(a)?, num(b.trim_start_matches('='))?)),
        None => num(s).map(|v| (v, v)),
    }
}

fn stdin_or(v: String) -> Result<String> {
    if v != "-" {
        return Ok(v);
    }
    let mut s = String::new();
    std::io::stdin().read_to_string(&mut s)?;
    Ok(s)
}

fn spawn_worker(lib: &Library) -> Result<()> {
    worker::spawn(lib, &std::env::current_exe()?)
}

fn run(cli: Cli) -> Result<()> {
    let root = Library::discover(cli.library.as_deref());
    let open = || -> Result<Library> {
        let lib = Library::open(&root)?;
        lib.sync()?;
        Ok(lib)
    };
    let keys = |lib: &Library, keys: &[String]| {
        keys.iter()
            .map(|k| lib.resolve_key(k))
            .collect::<Result<Vec<_>>>()
    };

    match cli.cmd {
        Cmd::Init { path } => {
            let lib = Library::init(&path.unwrap_or(root))?;
            print_json(json!({ "library": lib.root }));
        }

        Cmd::Add(a) => {
            let lib = open()?;
            let opts = AddOptions {
                tags: a.tags,
                key: a.key,
                file: a.file,
                no_convert: a.no_convert,
            };
            let mut res = ingest::add(&lib, &a.input, &opts)?;
            if res.conversion.status == stacks::meta::Status::Pending {
                spawn_worker(&lib)?;
                if a.wait {
                    res.conversion =
                        worker::wait(&lib, &res.key, a.timeout.map(Duration::from_secs))?
                            .stacks
                            .conversion;
                }
            }
            let failed = res.conversion.status == stacks::meta::Status::Failed && a.wait;
            print_json(&res);
            if failed {
                std::process::exit(stacks::Code::Converter.exit_code());
            }
        }

        Cmd::Attach {
            key,
            file_or_url,
            label,
            primary,
            wait,
        } => {
            let lib = open()?;
            let key = lib.resolve_key(&key)?;
            let mut res = ingest::attach(&lib, &key, &file_or_url, label, primary)?;
            if res.conversion.status == stacks::meta::Status::Pending {
                spawn_worker(&lib)?;
                if wait {
                    res.conversion = worker::wait(&lib, &key, None)?.stacks.conversion;
                }
            }
            print_json(&res);
        }

        Cmd::Search(s) | Cmd::List(s) => {
            let lib = open()?;
            let (year_from, year_to) = s
                .year
                .as_deref()
                .map(parse_range)
                .transpose()?
                .unwrap_or_default();
            let q = Query {
                text: (!s.query.is_empty()).then(|| s.query.join(" ")),
                raw: s.raw,
                tags: s.tags,
                not_tags: s.not_tags,
                kind: s.kind,
                year_from: year_from.map(|y| y as i64),
                year_to: year_to.map(|y| y as i64),
                needs_review: s.needs_review,
                no_cover: s.no_cover,
                waiting: s.waiting,
                marks: None,
                status: s.status.into_iter().collect(),
                limit: s.limit,
            };
            let hits = lib.index.search(&q)?;
            print_json(json!({ "count": hits.len(), "items": hits }));
        }

        Cmd::Show { key } => {
            let lib = open()?;
            print_json(ops::show(&lib, &lib.resolve_key(&key)?)?);
        }

        Cmd::Read(r) => {
            let lib = open()?;
            let key = lib.resolve_key(&r.key)?;
            let range = r.range.as_deref().map(parse_range).transpose()?;
            let lines = r.lines.as_deref().map(parse_range).transpose()?;
            let opts = ReadOpts {
                sections: r.section,
                heading: r.heading,
                range: range.map(|(a, b)| (a.unwrap_or(1), b.unwrap_or(usize::MAX))),
                lines: lines.map(|(a, b)| (a.unwrap_or(1), b.unwrap_or(usize::MAX / 2))),
                frontmatter: r.frontmatter,
            };
            print_text(&ops::read(&lib, &key, &opts)?);
        }

        Cmd::Path { key, what } => {
            let lib = open()?;
            let key = lib.resolve_key(&key)?;
            let path = match what.as_str() {
                "dir" => lib.dir(&key),
                "content" => lib.path(&key, CONTENT),
                "notes" => lib.path(&key, NOTES),
                "meta" => lib.path(&key, META),
                "original" => {
                    let m = lib.load(&key)?;
                    let f = m.primary().ok_or_else(|| {
                        stacks::Error::new(
                            stacks::Code::NotFound,
                            format!("{key} has no original file"),
                        )
                    })?;
                    lib.path(&key, &f.path)
                }
                other => {
                    let msg =
                        format!("unknown path kind '{other}' (dir|content|original|notes|meta)");
                    return Err(stacks::Error::new(stacks::Code::InvalidInput, msg));
                }
            };
            println!("{}", path.display());
        }

        Cmd::Tag { op } => {
            let lib = open()?;
            let (key, tags) = match op {
                TagOp::Add { key, tags } => {
                    let key = lib.resolve_key(&key)?;
                    let tags = ops::tag(&lib, &key, &tags, &[])?;
                    (key, tags)
                }
                TagOp::Rm { key, tags } => {
                    let key = lib.resolve_key(&key)?;
                    let tags = ops::tag(&lib, &key, &[], &tags)?;
                    (key, tags)
                }
            };
            print_json(json!({ "key": key, "tags": tags }));
        }

        Cmd::Tags { prefix } => {
            let lib = open()?;
            let tags = lib.index.tag_counts(prefix.as_deref())?;
            print_json(
                tags.iter()
                    .map(|(tag, count)| json!({ "tag": tag, "count": count }))
                    .collect::<Vec<_>>(),
            );
        }

        Cmd::Note { key, append, set } => {
            let lib = open()?;
            let key = lib.resolve_key(&key)?;
            if let Some(a) = append {
                ops::notes_append(&lib, &key, &stdin_or(a)?)?;
            } else if let Some(s) = set {
                ops::notes_set(&lib, &key, &stdin_or(s)?)?;
            }
            print_text(&lib.read(&key, NOTES).unwrap_or_default());
        }

        Cmd::Set {
            key,
            field,
            value,
            unset,
        } => {
            let lib = open()?;
            let key = lib.resolve_key(&key)?;
            let value = if unset { None } else { value };
            let m = ops::set_field(&lib, &key, &field, value.as_deref())?;
            print_json(json!({ "key": key, "csl": m.to_csl_json() }));
        }

        Cmd::Rm { keys: ks } => {
            let lib = open()?;
            let mut removed = Vec::new();
            for key in keys(&lib, &ks)? {
                let trash = ops::trash(&lib, &key)?;
                removed.push(json!({ "key": key, "trash": trash }));
            }
            print_json(removed);
        }

        Cmd::Rename { key, new_key } => {
            let lib = open()?;
            let key = lib.resolve_key(&key)?;
            let dir = ops::rename(&lib, &key, &new_key)?;
            print_json(json!({ "old": key, "new": new_key, "dir": dir }));
        }

        Cmd::Export {
            keys: ks,
            tags,
            kind,
            format,
            output,
        } => {
            let lib = open()?;
            let format = export::Format::parse(&format)?;
            let mut ks = keys(&lib, &ks)?;
            if ks.is_empty() {
                let q = Query {
                    tags,
                    kind,
                    ..Query::default()
                };
                ks = lib.index.search(&q)?.into_iter().map(|h| h.key).collect();
                ks.sort();
            }
            let metas = ks.iter().map(|k| lib.load(k)).collect::<Result<Vec<_>>>()?;
            let text = export::export(&metas, format);
            match output {
                Some(path) => {
                    stacks::util::atomic_write(&path, text.as_bytes())?;
                    print_json(json!({ "path": path, "count": metas.len() }));
                }
                None => print!("{text}"),
            }
        }

        Cmd::Guide => print_text(AGENTS_MD),

        Cmd::Extension {
            dir,
            browser,
            no_open,
        } => {
            let dir = dir.unwrap_or_else(extension::default_dir);
            print_json(extension::install(&dir, browser.as_deref(), !no_open)?);
        }

        Cmd::Jobs => {
            let lib = open()?;
            let status = ["pending", "running", "failed"].map(String::from).to_vec();
            let items = lib.index.search(&Query {
                status,
                ..Query::default()
            })?;
            let errors: Vec<Json> = items
                .iter()
                .filter(|h| h.status == "failed")
                .map(|h| json!({ "key": h.key, "error": lib.load(&h.key).ok().and_then(|m| m.stacks.conversion.error) }))
                .collect();
            print_json(
                json!({ "worker_running": worker::is_running(&lib), "items": items, "errors": errors }),
            );
        }

        Cmd::Worker { exit_when_idle } => {
            let lib = open()?;
            let processed = worker::run(&lib, exit_when_idle)?;
            print_json(json!({ "processed": processed }));
        }

        Cmd::Reconvert {
            keys: ks,
            all,
            failed,
            wait,
        } => {
            let lib = open()?;
            let ks = if all || failed {
                let status = if failed {
                    vec!["failed".into()]
                } else {
                    vec![]
                };
                lib.index
                    .search(&Query {
                        status,
                        ..Query::default()
                    })?
                    .into_iter()
                    .map(|h| h.key)
                    .collect()
            } else {
                keys(&lib, &ks)?
            };
            let ks = ops::reconvert(&lib, &ks, all || failed)?;
            if !ks.is_empty() {
                spawn_worker(&lib)?;
            }
            let mut results = Vec::new();
            for key in &ks {
                let conversion = if wait {
                    worker::wait(&lib, key, None)?.stacks.conversion
                } else {
                    lib.load(key)?.stacks.conversion
                };
                results.push(json!({ "key": key, "conversion": conversion }));
            }
            print_json(results);
        }

        Cmd::Serve { bind } => {
            let lib = open()?;
            let addr = bind.unwrap_or_else(|| lib.config.web.bind.clone());
            drop(lib);
            stacks::web::serve(&root, &addr)?;
        }
        Cmd::Reindex => {
            let lib = Library::open(&root)?;
            let report = ops::reindex(&lib)?;
            if report.queued > 0 {
                spawn_worker(&lib)?;
            }
            print_json(report);
        }

        Cmd::Doctor => {
            let lib = open()?;
            let checks = ops::doctor(&lib)?;
            print_json(
                json!({ "ok": checks.iter().all(|c| c.ok), "library": lib.root, "checks": checks }),
            );
        }
    }
    Ok(())
}
