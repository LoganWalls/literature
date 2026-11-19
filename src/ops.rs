//! Item operations behind the CLI: show, read, tag, notes, set, rename, rm, reconvert,
//! reindex, doctor.

use crate::error::Result;
use crate::ident;
use crate::ingest::clean_tags;
use crate::library::{Library, CONTENT, META, NOTES};
use crate::meta::{Conversion, Date, FileEntry, Kind, Meta, Name, Status};
use crate::outline::{self, body_start, Figure, Section};
use crate::util::{atomic_write, which};
use serde::Serialize;
use serde_json::Value as Json;
use std::path::{Path, PathBuf};

/// Reading statuses, kept as `status/<name>` tags.
pub const STATUSES: [&str; 3] = ["to-read", "reading", "read"];

/// An item's details: `stacks show`, and the web page's details pane.
#[derive(Debug, Serialize)]
pub struct ItemView {
    pub key: String,
    pub title: String,
    pub authors: Vec<String>,
    /// "Smith", "Smith & Doe", "Smith et al.".
    pub authors_short: String,
    pub year: Option<i64>,
    pub kind: Kind,
    pub tags: Vec<String>,
    /// Reading status, from the `status/...` tag.
    pub status: Option<String>,
    pub added: String,
    pub needs_review: bool,
    /// A paper with no stored file: waiting for its PDF.
    pub waiting: bool,
    /// The chosen cover figure (`stacks set <key> cover <path>`), if any.
    pub cover: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arxiv: Option<String>,
    /// All CSL fields.
    pub csl: Json,
    pub files: Vec<FileEntry>,
    pub conversion: Conversion,
    /// Null until content.md exists.
    pub content_tokens: Option<usize>,
    pub notes_tokens: Option<usize>,
    pub outline: Vec<Section>,
    /// Images in content.md with their captions: the candidates for `cover`.
    pub figures: Vec<Figure>,
    pub dir: PathBuf,
}

pub fn show(lib: &Library, key: &str) -> Result<ItemView> {
    let m = lib.load(key)?;
    let content = lib.read(key, CONTENT);
    let status = (m.stacks.tags.iter())
        .find_map(|t| t.strip_prefix("status/"))
        .filter(|s| STATUSES.contains(s));
    Ok(ItemView {
        key: key.into(),
        title: m.title.clone(),
        authors: m.author.iter().map(Name::display).collect(),
        authors_short: m.authors_short(),
        year: m.year(),
        kind: m.stacks.kind,
        tags: m.stacks.tags.clone(),
        status: status.map(Into::into),
        added: m.stacks.added.clone(),
        needs_review: m.stacks.needs_review,
        waiting: m.stacks.kind == Kind::Paper && m.stacks.files.is_empty(),
        cover: m.stacks.cover.clone(),
        arxiv: m.stacks.arxiv.clone(),
        csl: m.to_csl_json(),
        files: m.stacks.files.clone(),
        conversion: m.stacks.conversion.clone(),
        content_tokens: content
            .as_deref()
            .map(|c| outline::tokens(&c[body_start(c)..])),
        notes_tokens: lib.read(key, NOTES).as_deref().map(outline::tokens),
        outline: content.as_deref().map(outline::outline).unwrap_or_default(),
        figures: content.as_deref().map(outline::figures).unwrap_or_default(),
        dir: lib.dir(key),
    })
}

/// What part of content.md to read. Section selectors combine; `lines` stands alone.
#[derive(Debug, Default)]
pub struct ReadOpts {
    /// Section numbers ("3.2"), outline ordinals ("#5") or exact headings; comma separated.
    pub sections: Vec<String>,
    /// First heading equal to, else containing, this text (case-insensitive).
    pub heading: Option<String>,
    /// Outline ordinals a..=b, read as one contiguous span.
    pub range: Option<(usize, usize)>,
    /// 1-based line numbers a..=b of content.md.
    pub lines: Option<(usize, usize)>,
    /// Include the TOML frontmatter when reading the whole document.
    pub frontmatter: bool,
}

pub fn read(lib: &Library, key: &str, opts: &ReadOpts) -> Result<String> {
    let text = lib.read(key, CONTENT).ok_or_else(|| {
        let c = lib.load(key).map(|m| m.stacks.conversion).unwrap_or_default();
        let error = c.error.as_deref().map(|e| format!("\nlast error: {}", crate::util::first_line(e)));
        err!(
            NotReady,
            "{key} has no content.md yet (conversion: {}). Try `stacks jobs`, `stacks reconvert {key} --wait`, \
             or read the original via `stacks path {key} original`.{}",
            c.status.as_str(),
            error.unwrap_or_default()
        )
    })?;
    if let Some((a, b)) = opts.lines {
        let lines: Vec<&str> = text
            .lines()
            .skip(a.saturating_sub(1))
            .take(b.saturating_sub(a) + 1)
            .collect();
        return Ok(lines.join("\n"));
    }
    let outline = outline::outline(&text);
    let mut spans = Vec::new();
    for want in opts
        .sections
        .iter()
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let w = want.trim_end_matches('.');
        let found = match w.strip_prefix('#').and_then(|n| n.parse::<usize>().ok()) {
            Some(n) => outline.iter().find(|s| s.ord == n),
            None => (outline
                .iter()
                .find(|s| s.number.as_deref().map(|x| x.trim_end_matches('.')) == Some(w)))
            .or_else(|| outline.iter().find(|s| s.heading.eq_ignore_ascii_case(w))),
        };
        let s = found.ok_or_else(|| {
            err!(
                NotFound,
                "no section '{want}' in {key}; see `stacks show {key}`"
            )
        })?;
        spans.push(s.span.clone());
    }
    if let Some(h) = &opts.heading {
        let h = h.to_lowercase();
        let s = (outline.iter().find(|s| s.heading.to_lowercase() == h))
            .or_else(|| {
                outline
                    .iter()
                    .find(|s| s.heading.to_lowercase().contains(&h))
            })
            .ok_or_else(|| err!(NotFound, "no heading matching '{h}' in {key}"))?;
        spans.push(s.span.clone());
    }
    if let Some((a, b)) = opts.range {
        let first = (outline.iter().find(|s| s.ord >= a && s.ord <= b))
            .ok_or_else(|| err!(NotFound, "no outline entries in range {a}..{b}"))?;
        let end = outline
            .iter()
            .find(|s| s.ord == b.saturating_add(1))
            .map_or(text.len(), |s| s.span.start);
        spans.push(first.span.start..end);
    }
    if spans.is_empty() {
        let start = if opts.frontmatter {
            0
        } else {
            body_start(&text)
        };
        return Ok(text[start..].into());
    }
    Ok(spans
        .into_iter()
        .map(|r| text[r].trim_end())
        .collect::<Vec<_>>()
        .join("\n\n"))
}

/// Add and remove tags; removing `status` also removes `status/...`. Returns the new tags.
pub fn tag(lib: &Library, key: &str, add: &[String], remove: &[String]) -> Result<Vec<String>> {
    let mut m = lib.load(key)?;
    for t in clean_tags(add)? {
        if !m.stacks.tags.contains(&t) {
            m.stacks.tags.push(t);
        }
    }
    for t in remove {
        let before = m.stacks.tags.len();
        m.stacks
            .tags
            .retain(|x| x != t && !x.starts_with(&format!("{t}/")));
        if m.stacks.tags.len() == before {
            return Err(err!(NotFound, "{key} has no tag '{t}'"));
        }
    }
    lib.save(&m)?;
    Ok(m.stacks.tags)
}

/// Append a paragraph to notes.md. Returns the whole file.
pub fn notes_append(lib: &Library, key: &str, text: &str) -> Result<String> {
    let mut notes = lib.read(key, NOTES).unwrap_or_default();
    if !notes.is_empty() {
        let sep = notes.len() - notes.trim_end_matches('\n').len();
        notes += &"\n".repeat(2usize.saturating_sub(sep));
    }
    notes += text.trim_end();
    notes += "\n";
    notes_set(lib, key, &notes)?;
    Ok(notes)
}

pub fn notes_set(lib: &Library, key: &str, text: &str) -> Result<()> {
    lib.load(key)?;
    atomic_write(&lib.path(key, NOTES), text.as_bytes())?;
    lib.reindex(key)
}

/// Set (`Some`) or remove (`None`) a metadata field: a CSL field by name (title, author,
/// issued, DOI, ...), or kind / needs_review / arxiv / cover.
pub fn set_field(lib: &Library, key: &str, field: &str, value: Option<&str>) -> Result<Meta> {
    let mut m = lib.load(key)?;
    let names = |v: &str| {
        v.split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Name::parse)
            .collect()
    };
    match (field.strip_prefix("stacks.").unwrap_or(field), value) {
        ("id" | "key" | "tags" | "files" | "conversion" | "added" | "source", _) => {
            return Err(err!(
                InvalidInput,
                "'{field}' can't be set (use rename, tag, attach or reconvert)"
            ))
        }
        ("title" | "type", None) => return Err(err!(InvalidInput, "{field} can't be removed")),
        ("title", Some(v)) => m.title = v.into(),
        ("type", Some(v)) => m.csl_type = v.into(),
        ("kind", v) => m.stacks.kind = Kind::parse(v.unwrap_or("paper"))?,
        ("needs_review", v) => {
            m.stacks.needs_review = match v.unwrap_or("false") {
                "true" | "yes" | "1" => true,
                "false" | "no" | "0" => false,
                other => {
                    return Err(err!(
                        InvalidInput,
                        "needs_review must be true or false, got '{other}'"
                    ))
                }
            }
        }
        ("author", v) => m.author = v.map(names).unwrap_or_default(),
        ("editor", v) => m.editor = v.map(names).unwrap_or_default(),
        ("issued" | "year" | "date", v) => {
            m.issued = v
                .map(|v| {
                    Date::parse(v).ok_or_else(|| {
                        err!(
                            InvalidInput,
                            "bad date '{v}' (use YYYY, YYYY-MM or YYYY-MM-DD)"
                        )
                    })
                })
                .transpose()?
        }
        ("DOI" | "doi", v) => {
            m.doi = v
                .map(|v| {
                    ident::normalize_doi(v).ok_or_else(|| err!(InvalidInput, "'{v}' is not a DOI"))
                })
                .transpose()?;
            if let Some(ax) = m.doi.as_deref().and_then(ident::arxiv_from_doi) {
                m.stacks.arxiv.get_or_insert(ax);
            }
        }
        ("arxiv", v) => {
            let parse = |v: &str| {
                ident::parse_arxiv(v)
                    .map(|(id, _)| id)
                    .ok_or_else(|| err!(InvalidInput, "'{v}' is not an arXiv id"))
            };
            m.stacks.arxiv = v.map(parse).transpose()?;
        }
        ("cover", v) => {
            if let Some(p) = v {
                let inside = Path::new(p)
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)));
                if !inside || !lib.path(key, p).is_file() {
                    return Err(err!(
                        NotFound,
                        "no file '{p}' in {key}; `stacks show {key}` lists the figures"
                    ));
                }
            }
            m.stacks.cover = v.map(Into::into);
        }
        ("container-title", v) => m.container_title = v.map(Into::into),
        ("URL", v) => m.url = v.map(Into::into),
        ("abstract", v) => m.abstract_ = v.map(Into::into),
        (k, _) if field.starts_with("stacks.") || k.is_empty() || k.contains(['.', ' ']) => {
            return Err(err!(InvalidInput, "unknown field '{field}'"))
        }
        (k, Some(v)) => {
            m.csl.insert(k.into(), v.into());
        }
        (k, None) => {
            m.csl.remove(k);
        }
    }
    lib.save(&m)?;
    Ok(m)
}

/// Change a citekey: move the folder and update content.md's frontmatter and the index.
pub fn rename(lib: &Library, old: &str, new: &str) -> Result<PathBuf> {
    crate::citekey::validate(new)?;
    let m = lib.load(old)?;
    if old == new {
        return Err(err!(
            InvalidInput,
            "the new citekey is the same as the old one"
        ));
    }
    if lib.dir(new).exists() {
        return Err(err!(Conflict, "citekey '{new}' already exists"));
    }
    if m.stacks.conversion.status == Status::Running {
        return Err(err!(
            Conflict,
            "{old} is being converted; retry when `stacks jobs` shows it finished"
        ));
    }
    std::fs::rename(lib.dir(old), lib.dir(new))?;
    lib.index.remove(old)?;
    if let Some(text) = lib.read(new, CONTENT) {
        let (front, body) = text.split_at(body_start(&text));
        let front = front.replacen(&format!("key = \"{old}\""), &format!("key = \"{new}\""), 1);
        atomic_write(&lib.path(new, CONTENT), (front + body).as_bytes())?;
    }
    lib.reindex(new)?;
    Ok(lib.dir(new))
}

/// Move an item folder to `.stacks/trash/<key>-<timestamp>`.
pub fn trash(lib: &Library, key: &str) -> Result<PathBuf> {
    if lib.load(key)?.stacks.conversion.status == Status::Running {
        return Err(err!(
            Conflict,
            "{key} is being converted; retry when `stacks jobs` shows it finished"
        ));
    }
    let dst = lib.state("trash").join(format!(
        "{key}-{}",
        chrono::Utc::now().format("%Y%m%dT%H%M%S")
    ));
    std::fs::rename(lib.dir(key), &dst)?;
    lib.index.remove(key)?;
    Ok(dst)
}

/// Queue items for conversion. Items with nothing to convert are an error, or with
/// `skip_unconvertible` are left alone. Returns the queued keys.
pub fn reconvert(lib: &Library, keys: &[String], skip_unconvertible: bool) -> Result<Vec<String>> {
    let mut queue = Vec::new();
    for key in keys {
        let m = lib.load(key)?;
        if !crate::convert::plans(&m).is_empty() {
            queue.push(m);
        } else if !skip_unconvertible {
            return Err(err!(
                InvalidInput,
                "{key}: nothing to convert (no original or source file)"
            ));
        }
    }
    for m in &mut queue {
        m.stacks.conversion.status = Status::Pending;
        lib.save(m)?;
    }
    Ok(queue.into_iter().map(|m| m.key).collect())
}

#[derive(Debug, Serialize)]
pub struct ReindexReport {
    pub items: usize,
    pub errors: Vec<(String, String)>,
    /// Items marked converted whose content.md is missing; queued again.
    pub requeued: Vec<String>,
    /// Items waiting for the worker (pending or interrupted), requeued ones included.
    pub queued: usize,
}

/// Rebuild the index from the folders.
pub fn reindex(lib: &Library) -> Result<ReindexReport> {
    lib.index.clear()?;
    let errors = lib.sync()?;
    let missing: Vec<String> = (lib.index.with_status("done")?.into_iter())
        .filter(|k| !lib.path(k, CONTENT).is_file())
        .collect();
    let requeued = reconvert(lib, &missing, true)?;
    let queued = lib.index.with_status("pending")?.len() + lib.index.with_status("running")?.len();
    Ok(ReindexReport {
        items: lib.index.keys()?.len(),
        errors,
        requeued,
        queued,
    })
}

#[derive(Debug, Serialize)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

/// Check converters, tools and library consistency.
pub fn doctor(lib: &Library) -> Result<Vec<Check>> {
    let mut checks = Vec::new();
    let mut check = |name: &str, ok: bool, detail: String| {
        checks.push(Check {
            name: name.into(),
            ok,
            detail,
        })
    };
    let found = |cmd: &Path, missing: &str| match which(cmd) {
        Some(p) => (true, p.display().to_string()),
        None => (false, format!("{} not found{missing}", cmd.display())),
    };

    let c = &lib.config.converters;
    for (name, cmd) in [("converter:pdf", &c.pdf), ("converter:html", &c.html)] {
        let (ok, detail) = match cmd.first() {
            None => (false, "not configured".into()),
            Some(first) => found(&crate::util::command_path(&lib.root, first), ""),
        };
        check(name, ok, detail);
    }
    let uses = |s: &str| c.pdf.iter().chain(&c.html).any(|x| x.contains(s));
    if uses("mineru") {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let (ok, detail) = if let Some(bin) = env("STACKS_MINERU") {
            found(Path::new(&bin), " (STACKS_MINERU)")
        } else if let Some(project) = env("STACKS_MINERU_PROJECT").map(PathBuf::from) {
            let (ok, problem) = if !project.join("pyproject.toml").is_file() {
                (false, " (no pyproject.toml)")
            } else if which(Path::new("uv")).is_none() {
                (false, " (uv not on PATH)")
            } else if !project.join(".venv/bin/mineru-kit").is_file() {
                (
                    true,
                    " (not synced yet; the first conversion runs `uv sync`)",
                )
            } else {
                (true, "")
            };
            (ok, format!("{} via uv{problem}", project.display()))
        } else {
            found(
                Path::new("mineru-kit"),
                " (set STACKS_MINERU_PROJECT=<stacks repo>/tools/mineru, or use `nix develop`)",
            )
        };
        check("tool:mineru", ok, detail);
    }
    if uses("defuddle") {
        let (ok, detail) = found(Path::new("npx"), " (install Node.js)");
        check("tool:npx", ok, detail);
    }
    let (ok, detail) = match (lib.config.tools.monolith.trim(), crate::page::monolith(lib)) {
        ("", _) => (true, "disabled: web pages are stored as raw HTML".into()),
        (_, Some(p)) => (true, p.display().to_string()),
        (m, None) => (
            false,
            format!("{m} not found; web pages are stored as raw HTML (images stay remote)"),
        ),
    };
    check("tool:monolith", ok, detail);
    for tool in ["pdftotext", "pdfinfo"] {
        let (ok, detail) = found(
            Path::new(tool),
            " (poppler); identifier sniffing in local PDFs is disabled",
        );
        check(&format!("tool:{tool}"), ok, detail);
    }

    for (key, e) in lib.sync()? {
        check(&format!("item:{key}"), false, e);
    }
    for entry in std::fs::read_dir(lib.root.join("items"))?.flatten() {
        if entry.path().is_dir() && !entry.path().join(META).is_file() {
            check(
                "orphan",
                false,
                format!("{} has no {META}", entry.path().display()),
            );
        }
    }
    let (mut failed, mut review) = (Vec::new(), Vec::new());
    for key in lib.index.keys()? {
        let Ok(m) = lib.load(&key) else { continue };
        for f in m
            .stacks
            .files
            .iter()
            .filter(|f| !lib.path(&key, &f.path).is_file())
        {
            check(
                &format!("item:{key}"),
                false,
                format!("listed file missing: {}", f.path),
            );
        }
        match m.stacks.conversion.status {
            Status::Done if !lib.path(&key, CONTENT).is_file() => check(
                &format!("item:{key}"),
                false,
                "converted but content.md is missing (run `stacks reindex`)".into(),
            ),
            Status::Failed => failed.push(key.clone()),
            _ => {}
        }
        if m.stacks.needs_review {
            review.push(key);
        }
    }
    let detail = match failed.is_empty() {
        true => "no failures".into(),
        false => format!(
            "failed: {} (see `stacks jobs`; retry with `stacks reconvert --failed`)",
            failed.join(", ")
        ),
    };
    check("conversions", failed.is_empty(), detail);
    let detail = match review.is_empty() {
        true => "none".into(),
        false => format!(
            "{} item(s) with guessed metadata: {}",
            review.len(),
            review.join(", ")
        ),
    };
    check("needs_review", true, detail);
    let queued = lib.index.with_status("pending")?.len() + lib.index.with_status("running")?.len();
    let running = crate::worker::is_running(lib);
    let detail = format!(
        "{queued} queued/running; worker {}",
        if running { "running" } else { "not running" }
    );
    check("worker", queued == 0 || running, detail);
    Ok(checks)
}
