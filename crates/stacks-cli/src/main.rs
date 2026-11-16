use clap::{Args, Parser, Subcommand};
use serde_json::{json, Value as Json};
use stacks_core::index::{Hit, Query};
use stacks_core::ingest::{self, AddOptions};
use stacks_core::ops::{self, ReadOpts};
use stacks_core::{export, worker, Error, Library, Result};
use std::io::Read as _;
use std::path::PathBuf;
use std::time::Duration;

/// stacks — a local literature library for agents and humans.
///
/// Items live in folders (items/<citekey>/ with meta.toml, original.pdf, content.md, notes.md);
/// a SQLite index under .stacks/ powers search. All commands accept --json.
#[derive(Parser)]
#[command(name = "stacks", version, max_term_width = 100)]
struct Cli {
    /// Library root (default: $STACKS_LIBRARY, an enclosing library, or ~/Stacks)
    #[arg(long, global = true)]
    library: Option<PathBuf>,
    /// Machine-readable JSON output (errors too: {"error": {"code", "message"}})
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a new library
    Init { path: Option<PathBuf> },
    /// Add a paper (DOI, arXiv id/URL, paper URL, local PDF) or a web page / post (URL, saved HTML)
    Add(AddArgs),
    /// Attach a file (or URL) to an existing item as a version, or as the primary original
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
    /// Show metadata, files, conversion status and the section outline with token counts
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
        /// Append text (use '-' to read stdin)
        #[arg(long, conflicts_with = "set")]
        append: Option<String>,
        /// Replace the notes entirely (use '-' to read stdin)
        #[arg(long)]
        set: Option<String>,
    },
    /// Set a metadata field: title, author ("Family, Given; ..."), issued (YYYY[-MM[-DD]]),
    /// container-title, DOI, type, kind, needs_review, stacks.arxiv, or any extra CSL field
    Set {
        key: String,
        field: String,
        value: Option<String>,
        /// Remove the field instead
        #[arg(long)]
        unset: bool,
    },
    /// Move items to .stacks/trash
    Rm { keys: Vec<String> },
    /// Change an item's citekey (renames its folder)
    Rename { key: String, new_key: String },
    /// Export citations as BibTeX or CSL-JSON (all items unless keys/filters are given)
    Export {
        keys: Vec<String>,
        /// Only items with this tag or its children (repeatable, AND)
        #[arg(long = "tag", short = 't')]
        tags: Vec<String>,
        #[arg(long)]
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
    /// Show the conversion job queue
    Jobs {
        /// Include finished jobs
        #[arg(long)]
        all: bool,
        /// Delete finished/failed job records
        #[arg(long)]
        clear: bool,
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    /// Run the conversion worker in the foreground
    Worker {
        /// Exit when the queue is empty
        #[arg(long)]
        exit_when_idle: bool,
    },
    /// Re-run conversion for items
    Reconvert {
        keys: Vec<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        failed: bool,
        #[arg(long)]
        wait: bool,
    },
    /// Rebuild the index from the item folders
    Reindex,
    /// Check converters, tools, and library consistency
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
    #[arg(long)]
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
    #[arg(long)]
    kind: Option<String>,
    /// Year or range: 2020, 2018..2022, 2020.., ..2015
    #[arg(long)]
    year: Option<String>,
    /// Only items whose metadata needs review
    #[arg(long)]
    needs_review: bool,
    /// Filter by conversion status: none|pending|running|done|failed
    #[arg(long)]
    status: Option<String>,
    /// Treat the query as raw FTS5 syntax (OR, NEAR, column filters, ...)
    #[arg(long)]
    raw: bool,
    #[arg(long, short = 'n', default_value_t = 50)]
    limit: usize,
}

#[derive(Args)]
struct ReadArgs {
    key: String,
    /// Section number(s) like 3.2, or outline ordinal like #5 (repeatable / comma separated)
    #[arg(long, short = 's')]
    section: Vec<String>,
    /// Section whose heading matches this text
    #[arg(long)]
    heading: Option<String>,
    /// Outline ordinal range a..b (from `show`)
    #[arg(long)]
    range: Option<String>,
    /// Line range a..b of content.md
    #[arg(long)]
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
    let cli = Cli::parse();
    let json_mode = cli.json;
    match run(cli) {
        Ok(()) => {}
        Err(e) => {
            if json_mode {
                println!(
                    "{}",
                    json!({"error": {"code": e.code.as_str(), "message": e.message}})
                );
            } else {
                eprintln!("error: {}", e.message);
            }
            std::process::exit(e.code.exit_code());
        }
    }
}

fn parse_range(s: &str) -> Result<(Option<i64>, Option<i64>)> {
    let bad = || Error::invalid(format!("bad range '{s}' (use a..b, a.., ..b, or a)"));
    let num = |x: &str| -> Result<Option<i64>> {
        if x.is_empty() {
            Ok(None)
        } else {
            x.trim().parse().map(Some).map_err(|_| bad())
        }
    };
    match s.split_once("..") {
        Some((a, b)) => Ok((num(a)?, num(b.trim_start_matches('='))?)),
        None => {
            let v = num(s)?;
            Ok((v, v))
        }
    }
}

fn read_arg(v: &str) -> Result<String> {
    if v == "-" {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        Ok(s)
    } else {
        Ok(v.to_string())
    }
}

fn exe() -> Result<PathBuf> {
    Ok(std::env::current_exe()?)
}

fn out(json_mode: bool, value: Json, human: impl FnOnce()) {
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&value).unwrap());
    } else {
        human();
    }
}

fn run(cli: Cli) -> Result<()> {
    let j = cli.json;
    let root = Library::discover(cli.library.as_deref());
    let open = || Library::open(&root);

    match cli.cmd {
        Cmd::Init { path } => {
            let p = path.unwrap_or(root.clone());
            let lib = Library::init(&p)?;
            out(j, json!({"library": lib.root}), || {
                println!("Initialized stacks library at {}", lib.root.display());
                println!(
                    "Tip: export STACKS_LIBRARY={} to use it from anywhere.",
                    lib.root.display()
                );
            });
        }

        Cmd::Add(a) => {
            let mut lib = open()?;
            let opts = AddOptions {
                tags: a.tags,
                no_convert: a.no_convert,
                key: a.key,
                file: a.file,
            };
            let res = ingest::add(&mut lib, &a.input, &opts)?;
            let mut final_job = None;
            if let Some(job) = res.job {
                worker::ensure_running(&lib, &exe()?)?;
                if a.wait {
                    if !j {
                        eprintln!("{}: converting (job {job})…", res.id);
                    }
                    final_job = Some(worker::wait_for(
                        &lib,
                        job,
                        a.timeout.map(Duration::from_secs),
                    )?);
                }
            }
            let conv = lib.load(&res.id).map(|m| m.stacks.conversion).ok();
            let failed = final_job.as_ref().is_some_and(|jb| jb.status == "failed");
            out(j, json!({"result": res, "conversion": conv}), || {
                let verb = match res.status {
                    ingest::AddStatus::Added => "added",
                    ingest::AddStatus::Merged => "merged into",
                    ingest::AddStatus::Exists => "exists:",
                };
                println!("{verb} {}  {}", res.id, res.title);
                for n in &res.notes {
                    println!("  · {n}");
                }
                if res.needs_review {
                    println!("  · metadata was guessed; check with `stacks show {}` and fix with `stacks set`", res.id);
                }
                if let Some(c) = &conv {
                    match (&final_job, res.job) {
                        (Some(_), _) => println!(
                            "  conversion: {}{}",
                            c.status.as_str(),
                            c.converter
                                .as_ref()
                                .map(|x| format!(" via {x}"))
                                .unwrap_or_default()
                        ),
                        (None, Some(job)) => {
                            println!("  conversion queued (job {job}); `stacks jobs` to check")
                        }
                        _ => {}
                    }
                }
            });
            if failed {
                let err = conv.and_then(|c| c.error).unwrap_or_default();
                if j {
                    // The result object above already carries conversion.status = "failed".
                    std::process::exit(stacks_core::Code::Converter.exit_code());
                }
                return Err(Error::converter(format!(
                    "{} was added but conversion failed: {}",
                    res.id,
                    err.lines().next().unwrap_or("")
                )));
            }
        }

        Cmd::Attach {
            key,
            file_or_url,
            label,
            primary,
            wait,
        } => {
            let mut lib = open()?;
            let key = lib.resolve_key(&key)?;
            let r = ingest::attach(&mut lib, &key, &file_or_url, label, primary)?;
            if let Some(job) = r.job {
                worker::ensure_running(&lib, &exe()?)?;
                if wait {
                    worker::wait_for(&lib, job, None)?;
                }
            }
            out(j, json!(r), || {
                if r.unchanged {
                    println!("{}: identical file already stored as {}", r.id, r.path);
                } else {
                    println!("{}: stored {} ({})", r.id, r.path, r.role);
                    for n in &r.notes {
                        println!("  · {n}");
                    }
                    if r.job.is_some() {
                        println!("  reconversion queued");
                    }
                }
            });
        }

        Cmd::Search(s) | Cmd::List(s) => {
            let lib = open()?;
            let (year_from, year_to) = match &s.year {
                Some(y) => parse_range(y)?,
                None => (None, None),
            };
            let q = Query {
                text: (!s.query.is_empty()).then(|| s.query.join(" ")),
                raw: s.raw,
                tags: s.tags,
                not_tags: s.not_tags,
                kind: s.kind,
                year_from,
                year_to,
                needs_review: s.needs_review.then_some(true),
                conversion: s.status,
                limit: s.limit,
            };
            let hits = lib.index.search(&q)?;
            out(j, json!({"count": hits.len(), "items": hits}), || {
                print_hits(&hits)
            });
        }

        Cmd::Show { key } => {
            let lib = open()?;
            let key = lib.resolve_key(&key)?;
            let v = ops::show(&lib, &key)?;
            out(j, json!(v), || print_show(&v));
        }

        Cmd::Read(r) => {
            let lib = open()?;
            let key = lib.resolve_key(&r.key)?;
            let range = match &r.range {
                Some(s) => match parse_range(s)? {
                    (Some(a), Some(b)) => Some((a as usize, b as usize)),
                    (Some(a), None) => Some((a as usize, usize::MAX)),
                    (None, Some(b)) => Some((1, b as usize)),
                    _ => None,
                },
                None => None,
            };
            let lines = match &r.lines {
                Some(s) => {
                    let (a, b) = parse_range(s)?;
                    Some((
                        a.unwrap_or(1) as usize,
                        b.map(|b| b as usize).unwrap_or(usize::MAX / 2),
                    ))
                }
                None => None,
            };
            let opts = ReadOpts {
                sections: r.section,
                heading: r.heading,
                range,
                lines,
                with_frontmatter: r.frontmatter,
            };
            let res = ops::read(&lib, &key, &opts)?;
            out(j, json!(res), || {
                print!("{}", res.text);
                if !res.text.ends_with('\n') {
                    println!();
                }
            });
        }

        Cmd::Path { key, what } => {
            let lib = open()?;
            let key = lib.resolve_key(&key)?;
            let m = lib.load(&key)?;
            let p = match what.as_str() {
                "dir" => lib.item_dir(&key),
                "content" => lib.content_path(&key),
                "notes" => lib.notes_path(&key),
                "meta" => lib.meta_path(&key),
                "original" => lib.item_dir(&key).join(
                    &m.primary_file()
                        .ok_or_else(|| Error::not_found(format!("{key} has no original file")))?
                        .path,
                ),
                other => {
                    return Err(Error::invalid(format!(
                        "unknown path kind '{other}' (dir|content|original|notes|meta)"
                    )))
                }
            };
            out(j, json!({"path": p, "exists": p.exists()}), || {
                println!("{}", p.display())
            });
        }

        Cmd::Tag { op } => {
            let mut lib = open()?;
            let (key, tags) = match op {
                TagOp::Add { key, tags } => {
                    let key = lib.resolve_key(&key)?;
                    let t = ops::tag(&mut lib, &key, &tags, &[])?;
                    (key, t)
                }
                TagOp::Rm { key, tags } => {
                    let key = lib.resolve_key(&key)?;
                    let t = ops::tag(&mut lib, &key, &[], &tags)?;
                    (key, t)
                }
            };
            out(j, json!({"id": key, "tags": tags}), || {
                println!("{key}: {}", tags.join(", "))
            });
        }

        Cmd::Tags { prefix } => {
            let lib = open()?;
            let tags = lib.index.tag_counts(prefix.as_deref())?;
            out(
                j,
                json!(tags
                    .iter()
                    .map(|(t, n)| json!({"tag": t, "count": n}))
                    .collect::<Vec<_>>()),
                || {
                    for (t, n) in &tags {
                        println!("{n:>5}  {t}");
                    }
                },
            );
        }

        Cmd::Note { key, append, set } => {
            let mut lib = open()?;
            let key = lib.resolve_key(&key)?;
            if let Some(a) = append {
                ops::notes_append(&mut lib, &key, &read_arg(&a)?)?;
            } else if let Some(s) = set {
                ops::notes_set(&mut lib, &key, &read_arg(&s)?)?;
            }
            let p = lib.notes_path(&key);
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            out(j, json!({"id": key, "path": p, "notes": text}), || {
                print!("{text}")
            });
        }

        Cmd::Set {
            key,
            field,
            value,
            unset,
        } => {
            let mut lib = open()?;
            let key = lib.resolve_key(&key)?;
            if value.is_none() && !unset {
                return Err(Error::invalid("give a value, or --unset"));
            }
            let m = ops::set_field(
                &mut lib,
                &key,
                &field,
                if unset { None } else { value.as_deref() },
            )?;
            out(j, json!({"id": key, "csl": m.to_csl_json()}), || {
                println!("{key}: updated {field}")
            });
        }

        Cmd::Rm { keys } => {
            let mut lib = open()?;
            let mut moved = Vec::new();
            for k in keys {
                let k = lib.resolve_key(&k)?;
                let dst = lib.trash(&k)?;
                moved.push(json!({"id": k, "trash": dst}));
            }
            out(j, json!(moved), || {
                for m in &moved {
                    println!(
                        "removed {} (moved to {})",
                        m["id"].as_str().unwrap_or(""),
                        m["trash"].as_str().unwrap_or("")
                    );
                }
            });
        }

        Cmd::Rename { key, new_key } => {
            let mut lib = open()?;
            let key = lib.resolve_key(&key)?;
            let r = ops::rename(&mut lib, &key, &new_key)?;
            out(j, json!(r), || println!("renamed {} -> {}", r.old, r.new));
        }

        Cmd::Export {
            keys,
            tags,
            kind,
            format,
            output,
        } => {
            let lib = open()?;
            let fmt = export::Format::parse(&format)?;
            let keys: Vec<String> = if keys.is_empty() {
                let q = Query {
                    tags,
                    kind,
                    limit: usize::MAX >> 1,
                    ..Default::default()
                };
                let mut ids: Vec<String> =
                    lib.index.search(&q)?.into_iter().map(|h| h.id).collect();
                ids.sort();
                ids
            } else {
                if !tags.is_empty() || kind.is_some() {
                    return Err(Error::invalid("give either keys or --tag/--kind filters"));
                }
                keys.iter()
                    .map(|k| lib.resolve_key(k))
                    .collect::<Result<_>>()?
            };
            let text = export::export(&lib, &keys, fmt)?;
            match &output {
                Some(p) => {
                    stacks_core::fsutil::atomic_write(p, text.as_bytes())?;
                    out(j, json!({"path": p, "count": keys.len()}), || {
                        eprintln!("wrote {} item(s) to {}", keys.len(), p.display())
                    });
                }
                None if j && fmt == export::Format::CslJson => print!("{text}"),
                None if j => println!("{}", json!({"count": keys.len(), "bibtex": text})),
                None => print!("{text}"),
            }
        }

        Cmd::Guide => {
            let text = stacks_core::library::AGENTS_MD;
            out(j, json!({"guide": text}), || print!("{text}"));
        }

        Cmd::Jobs { all, clear, limit } => {
            let lib = open()?;
            if clear {
                let n = lib.index.clear_finished_jobs()?;
                out(j, json!({"cleared": n}), || {
                    println!("cleared {n} finished job(s)")
                });
                return Ok(());
            }
            let jobs = lib.index.jobs(all, limit)?;
            let running = worker::is_running(&lib);
            out(j, json!({"worker_running": running, "jobs": jobs}), || {
                println!("worker: {}", if running { "running" } else { "idle" });
                if jobs.is_empty() {
                    println!("no {}jobs", if all { "" } else { "pending or failed " });
                }
                for jb in &jobs {
                    let err = jb
                        .error
                        .as_deref()
                        .map(|e| format!("  {}", e.lines().next().unwrap_or("")))
                        .unwrap_or_default();
                    println!(
                        "{:>5}  {:<8} {:<8} {}{err}",
                        jb.id, jb.status, jb.kind, jb.item_id
                    );
                }
            });
        }

        Cmd::Worker { exit_when_idle } => {
            let mut lib = open()?;
            let n = worker::run(&mut lib, exit_when_idle, &mut |m| {
                eprintln!("[{}] {m}", chrono_now());
            })?;
            out(j, json!({"processed": n}), || {
                eprintln!("worker exiting; processed {n} job(s)")
            });
        }

        Cmd::Reconvert {
            keys,
            all,
            failed,
            wait,
        } => {
            let mut lib = open()?;
            let keys: Vec<String> = if all || failed {
                let q = Query {
                    conversion: failed.then(|| "failed".to_string()),
                    limit: usize::MAX >> 1,
                    ..Default::default()
                };
                lib.index.search(&q)?.into_iter().map(|h| h.id).collect()
            } else {
                keys.iter()
                    .map(|k| lib.resolve_key(k))
                    .collect::<Result<_>>()?
            };
            if keys.is_empty() {
                return Err(Error::invalid(
                    "nothing to reconvert (give keys, --all or --failed)",
                ));
            }
            let jobs = ops::reconvert(&mut lib, &keys)?;
            worker::ensure_running(&lib, &exe()?)?;
            let mut results = Vec::new();
            if wait {
                for (k, jb) in &jobs {
                    let r = worker::wait_for(&lib, *jb, None)?;
                    results.push(json!({"id": k, "status": r.status, "error": r.error}));
                }
            }
            out(
                j,
                json!({"queued": jobs.iter().map(|(k, jb)| json!({"id": k, "job": jb})).collect::<Vec<_>>(), "results": results}),
                || {
                    if wait {
                        for r in &results {
                            println!(
                                "{}: {}",
                                r["id"].as_str().unwrap_or(""),
                                r["status"].as_str().unwrap_or("")
                            );
                        }
                    } else {
                        println!("queued {} conversion job(s)", jobs.len());
                    }
                },
            );
        }

        Cmd::Reindex => {
            let mut lib = Library::open_no_sync(&root)?;
            let r = ops::reindex(&mut lib)?;
            if !r.requeued.is_empty() {
                worker::ensure_running(&lib, &exe()?)?;
            }
            out(j, json!(r), || {
                println!("indexed {} item(s)", r.items);
                for (id, e) in &r.errors {
                    println!("  error in {id}: {e}");
                }
                if !r.requeued.is_empty() {
                    println!("  re-queued conversion for: {}", r.requeued.join(", "));
                }
            });
        }

        Cmd::Doctor => {
            let mut lib = open()?;
            let checks = ops::doctor(&mut lib)?;
            let ok = checks.iter().all(|c| c.ok);
            out(
                j,
                json!({"ok": ok, "library": lib.root, "checks": checks}),
                || {
                    println!("library: {}", lib.root.display());
                    for c in &checks {
                        println!(
                            "{} {:<22} {}",
                            if c.ok { "ok  " } else { "FAIL" },
                            c.name,
                            c.detail
                        );
                    }
                },
            );
        }
    }
    Ok(())
}

fn chrono_now() -> String {
    stacks_core::fsutil::now_rfc3339()
}

fn print_hits(hits: &[Hit]) {
    if hits.is_empty() {
        println!("no matches");
        return;
    }
    for h in hits {
        let year = h
            .year
            .map(|y| y.to_string())
            .unwrap_or_else(|| "n.d.".into());
        let mut flags = String::new();
        if h.conversion != "done" && h.conversion != "none" {
            flags.push_str(&format!(" [{}]", h.conversion));
        }
        if h.needs_review {
            flags.push_str(" [needs review]");
        }
        println!("{}  {} ({year}) {}{flags}", h.id, h.authors, h.title);
        if !h.tags.is_empty() {
            println!("    tags: {}", h.tags.join(", "));
        }
        if let Some(s) = &h.snippet {
            println!(
                "    … {}",
                s.split_whitespace().collect::<Vec<_>>().join(" ")
            );
        }
    }
}

fn print_show(v: &ops::ItemView) {
    println!("{}", v.id);
    println!("  title:    {}", v.title);
    if !v.authors.is_empty() {
        println!("  authors:  {}", v.authors.join("; "));
    }
    if let Some(y) = v.year {
        println!("  year:     {y}");
    }
    if let Some(c) = v.csl.get("container-title").and_then(|c| c.as_str()) {
        println!("  in:       {c}");
    }
    if let Some(d) = v.csl.get("DOI").and_then(|c| c.as_str()) {
        println!("  doi:      {d}");
    }
    if let Some(a) = &v.identifiers.arxiv {
        println!("  arxiv:    {a}");
    }
    println!(
        "  type:     {} ({})",
        v.csl.get("type").and_then(|c| c.as_str()).unwrap_or(""),
        v.kind
    );
    println!(
        "  tags:     {}",
        if v.tags.is_empty() {
            "-".into()
        } else {
            v.tags.join(", ")
        }
    );
    if v.needs_review {
        println!("  ! metadata needs review");
    }
    println!("  files:");
    for f in &v.files {
        println!(
            "    {:<10} {}{}",
            f.role.as_str(),
            f.path,
            f.label
                .as_ref()
                .map(|l| format!("  ({l})"))
                .unwrap_or_default()
        );
    }
    let c = &v.conversion;
    println!(
        "  content:  {}{}{}",
        c.status.as_str(),
        c.converter
            .as_ref()
            .map(|x| format!(" via {x}"))
            .unwrap_or_default(),
        v.content_tokens
            .map(|t| format!(", ~{t} tokens"))
            .unwrap_or_default()
    );
    if let Some(e) = &c.error {
        println!("  error:    {}", e.lines().next().unwrap_or(""));
    }
    if let Some(t) = v.notes_tokens {
        println!("  notes:    ~{t} tokens");
    }
    if !v.outline.is_empty() {
        println!(
            "  outline:  (read with `stacks read {} --section N` or `--range a..b`)",
            v.id
        );
        for s in &v.outline {
            let indent = "  ".repeat(s.level.saturating_sub(1) as usize);
            println!(
                "    #{:<3} {indent}{}  (~{} tok)",
                s.ord, s.heading, s.tokens
            );
        }
    }
    println!("  dir:      {}", v.paths["dir"].as_str().unwrap_or(""));
}
