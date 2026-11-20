use clap::{Args, Parser, Subcommand};
use serde_json::json;
use stacks::export::{self, Format};
use stacks::index::Query;
use stacks::ingest::{self, AddOptions};
use stacks::library::{AGENTS_MD, NOTES};
use stacks::meta::{Conversion, Kind, Status};
use stacks::ops::{self, ReadOpts};
use stacks::{extension, worker, Code, Error, Library, Result};
use std::io::Read as _;
use std::path::PathBuf;
use std::time::Duration;

/// stacks — a local literature library for agents and humans.
///
/// Items live in folders (items/<citekey>/ with meta.toml, original.pdf, content.md, notes.md);
/// a SQLite index under .stacks/ powers search. Commands print JSON, except read, note, export
/// and guide, which print text. Errors are JSON on stderr: {"error": {"code", "message"}}.
/// `stacks guide` prints the guide for agents.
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
    /// Add a paper (DOI, arXiv id/URL, pmid:<id>, paper URL, local PDF), a book (ISBN) or a web page (URL, saved HTML)
    Add(AddArgs),
    /// Store a file (or a fresh download of a URL) in an item, as a version or the primary original
    Attach {
        key: String,
        file_or_url: String,
        /// A short name for this version, e.g. "published" or "arxiv-v1"
        #[arg(long)]
        label: Option<String>,
        /// Make this the primary original (the old one becomes a version)
        #[arg(long)]
        primary: bool,
        #[command(flatten)]
        wait: WaitArgs,
    },
    /// Full-text search (title, authors, abstract, tags, notes, content) with filters
    Search(SearchArgs),
    /// List items (search without a query)
    List(SearchArgs),
    /// Metadata, files, conversion status and the section outline with token counts
    Show { key: String },
    /// Print content.md, or selected sections of it
    Read(ReadArgs),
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
        #[arg(long, conflicts_with = "set", allow_hyphen_values = true)]
        append: Option<String>,
        /// Replace the notes entirely ('-' reads stdin)
        #[arg(long, allow_hyphen_values = true)]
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
        #[arg(long, value_enum, conflicts_with = "keys")]
        kind: Option<Kind>,
        #[arg(long, short = 'f', value_enum, default_value_t = Format::Bibtex)]
        format: Format,
        /// Write to a file instead of stdout
        #[arg(long, short = 'o')]
        output: Option<PathBuf>,
    },
    /// Print the guide for agents: workflows and conventions for using stacks
    Guide,
    /// Convert the queued items in the foreground; exits when the queue is empty
    Worker,
    /// Queue items for conversion again
    Reconvert {
        #[arg(required_unless_present_any = ["all", "failed"])]
        keys: Vec<String>,
        /// Every item that has something to convert
        #[arg(long, conflicts_with = "keys")]
        all: bool,
        /// Every item whose last conversion failed
        #[arg(long, conflicts_with = "keys")]
        failed: bool,
        #[command(flatten)]
        wait: WaitArgs,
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
    #[command(flatten)]
    wait: WaitArgs,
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
struct WaitArgs {
    /// Block until conversion finishes; exit with 1 if it failed
    #[arg(long)]
    wait: bool,
    /// Max seconds to wait with --wait
    #[arg(long, requires = "wait")]
    timeout: Option<u64>,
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
    #[arg(long, value_enum)]
    kind: Option<Kind>,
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
    /// Conversion status (repeatable, any of them): `--status pending --status running
    /// --status failed` is the conversion queue
    #[arg(long, value_enum)]
    status: Vec<Status>,
    /// Treat the query as raw FTS5 syntax (OR, NEAR, "phrases", column filters, ...)
    #[arg(long)]
    raw: bool,
    #[arg(long, short = 'n', default_value_t = 50)]
    limit: usize,
}

#[derive(Args)]
struct ReadArgs {
    key: String,
    /// Section number like 3.2, outline ordinal like #5, or heading text (the exact heading,
    /// else the first containing it); repeatable or comma separated
    #[arg(long, short = 's')]
    section: Vec<String>,
    /// Outline ordinal range a..b (from `show`)
    #[arg(long)]
    range: Option<String>,
    /// Line range a..b of content.md
    #[arg(long, conflicts_with_all = ["section", "range"])]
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
    let cli = Cli::try_parse().unwrap_or_else(|e| {
        use clap::error::ErrorKind::*;
        // Help asked for goes to stdout; help shown because a command is missing, to stderr.
        if matches!(
            e.kind(),
            DisplayHelp | DisplayVersion | DisplayHelpOnMissingArgumentOrSubcommand
        ) {
            e.exit();
        }
        let message = e.render().to_string();
        fail(&Error::new(
            Code::InvalidInput,
            message.trim_start_matches("error: ").trim_end(),
        ))
    });
    if let Err(e) = run(cli) {
        fail(&e);
    }
}

fn fail(e: &Error) -> ! {
    eprintln!("{}", json!({ "error": e }));
    std::process::exit(e.code.exit_code());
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
            Error::new(
                Code::InvalidInput,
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

/// Start the worker for whatever was queued and, with `--wait`, wait for each item.
/// Returns whether a conversion that was waited for failed.
fn convert(lib: &Library, items: &mut [(&str, &mut Conversion)], w: &WaitArgs) -> Result<bool> {
    for (_, c) in items.iter() {
        worker::start(lib, c)?;
    }
    if !w.wait {
        return Ok(false);
    }
    let timeout = w.timeout.map(Duration::from_secs);
    for (key, c) in items.iter_mut() {
        **c = worker::wait(lib, key, timeout)?.stacks.conversion;
    }
    Ok(items.iter().any(|(_, c)| c.status == Status::Failed))
}

/// Exit with 1 after the result was printed, when a conversion waited for failed.
fn exit_if(failed: bool) {
    if failed {
        std::process::exit(Code::Converter.exit_code());
    }
}

fn run(cli: Cli) -> Result<()> {
    let root = Library::discover(cli.library.as_deref());
    // Items whose folder can't be read drop out of the index; say so on every command.
    let open = || -> Result<Library> {
        let lib = Library::open(&root)?;
        for (key, message) in lib.sync()? {
            eprintln!(
                "{}",
                json!({ "warning": { "key": key, "message": message } })
            );
        }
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
            let failed = convert(&lib, &mut [(&res.key, &mut res.conversion)], &a.wait)?;
            print_json(&res);
            exit_if(failed);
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
            let failed = convert(&lib, &mut [(&key, &mut res.conversion)], &wait)?;
            print_json(&res);
            exit_if(failed);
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
                status: s.status,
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
                range: range.map(|(a, b)| (a.unwrap_or(1), b.unwrap_or(usize::MAX))),
                lines: lines.map(|(a, b)| (a.unwrap_or(1), b)),
                frontmatter: r.frontmatter,
            };
            print_text(&ops::read(&lib, &key, &opts)?);
        }

        Cmd::Tag { op } => {
            let lib = open()?;
            let (key, add, remove) = match op {
                TagOp::Add { key, tags } => (key, tags, vec![]),
                TagOp::Rm { key, tags } => (key, vec![], tags),
            };
            let key = lib.resolve_key(&key)?;
            let tags = ops::tag(&lib, &key, &add, &remove)?;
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

        Cmd::Extension { dir, no_open } => {
            let dir = dir.unwrap_or_else(extension::default_dir);
            print_json(extension::install(&dir, !no_open)?);
        }

        Cmd::Worker => {
            let lib = open()?;
            let processed = worker::run(&lib)?;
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
                let q = Query {
                    status: if failed { vec![Status::Failed] } else { vec![] },
                    ..Query::default()
                };
                lib.index.search(&q)?.into_iter().map(|h| h.key).collect()
            } else {
                keys(&lib, &ks)?
            };
            let ks = ops::reconvert(&lib, &ks, all || failed)?;
            let mut conversions = (ks.iter())
                .map(|k| Ok(lib.load(k)?.stacks.conversion))
                .collect::<Result<Vec<_>>>()?;
            let mut items: Vec<_> = ks
                .iter()
                .map(String::as_str)
                .zip(&mut conversions)
                .collect();
            let failed = convert(&lib, &mut items, &wait)?;
            let results: Vec<_> = (ks.iter().zip(&conversions))
                .map(|(key, c)| json!({ "key": key, "conversion": c }))
                .collect();
            print_json(results);
            exit_if(failed);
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
                worker::spawn(&lib)?;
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
