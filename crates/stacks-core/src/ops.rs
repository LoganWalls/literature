//! Item-level operations behind the CLI: show, read, tags, notes, set, reconvert, doctor.

use crate::config::{resolve_command, which};
use crate::error::{Error, Result};
use crate::fsutil::atomic_write;
use crate::ingest::validate_tag;
use crate::library::Library;
use crate::meta::{ConvStatus, CslDate, Kind, Meta, Name, META_FILE};
use crate::outline::{body_start, estimate_tokens, Section};
use serde::Serialize;
use serde_json::{json, Value as Json};

// ---------------- show ----------------

#[derive(Debug, Serialize)]
pub struct OutlineEntry {
    pub ord: usize,
    pub level: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<String>,
    pub heading: String,
    pub tokens: usize,
}

#[derive(Debug, Serialize)]
pub struct ItemView {
    pub id: String,
    pub title: String,
    pub authors: Vec<String>,
    pub year: Option<i64>,
    pub kind: String,
    pub tags: Vec<String>,
    pub needs_review: bool,
    pub csl: Json,
    pub identifiers: crate::meta::Identifiers,
    pub files: Vec<crate::meta::FileEntry>,
    pub conversion: crate::meta::Conversion,
    pub content_tokens: Option<usize>,
    pub notes_tokens: Option<usize>,
    pub outline: Vec<OutlineEntry>,
    pub paths: Json,
}

pub fn show(lib: &Library, key: &str) -> Result<ItemView> {
    let m = lib.load(key)?;
    let content = std::fs::read_to_string(lib.content_path(key)).ok();
    let notes = std::fs::read_to_string(lib.notes_path(key)).ok();
    let outline = lib
        .index
        .sections(key)?
        .into_iter()
        .map(|s| OutlineEntry {
            ord: s.ord,
            level: s.level,
            number: s.number,
            heading: s.heading,
            tokens: s.tokens,
        })
        .collect();
    let dir = lib.item_dir(key);
    let paths = json!({
        "dir": dir,
        "meta": dir.join(META_FILE),
        "content": content.as_ref().map(|_| lib.content_path(key)),
        "original": m.primary_file().map(|f| dir.join(&f.path)),
        "notes": lib.notes_path(key),
    });
    Ok(ItemView {
        id: key.into(),
        title: m.title.clone(),
        authors: m.author.iter().map(|a| a.display()).collect(),
        year: m.year(),
        kind: m.stacks.kind.as_str().into(),
        tags: m.stacks.tags.clone(),
        needs_review: m.stacks.needs_review,
        csl: m.to_csl_json(),
        identifiers: m.stacks.identifiers.clone(),
        files: m.stacks.files.clone(),
        conversion: m.stacks.conversion.clone(),
        content_tokens: content
            .as_deref()
            .map(|c| estimate_tokens(&c[body_start(c)..])),
        notes_tokens: notes.as_deref().map(estimate_tokens),
        outline,
        paths,
    })
}

// ---------------- read ----------------

#[derive(Debug, Default)]
pub struct ReadOpts {
    /// Section numbers ("3.2") or outline ordinals ("#5"), comma separated.
    pub sections: Vec<String>,
    /// Case-insensitive heading substring.
    pub heading: Option<String>,
    /// Outline ordinal range (inclusive).
    pub range: Option<(usize, usize)>,
    /// Line range (1-based, inclusive) of content.md.
    pub lines: Option<(usize, usize)>,
    pub with_frontmatter: bool,
}

#[derive(Debug, Serialize)]
pub struct ReadResult {
    pub id: String,
    pub sections: Vec<String>,
    pub tokens: usize,
    pub text: String,
}

pub fn read(lib: &Library, key: &str, opts: &ReadOpts) -> Result<ReadResult> {
    let m = lib.load(key)?;
    let text = std::fs::read_to_string(lib.content_path(key)).map_err(|_| {
        Error::not_ready(format!(
            "{key} has no content.md yet (conversion: {}). Try `stacks jobs`, `stacks reconvert {key} --wait`, or read the original via `stacks path {key} original`.{}",
            m.stacks.conversion.status.as_str(),
            m.stacks.conversion.error.as_deref().map(|e| format!("\nlast error: {}", e.lines().next().unwrap_or(""))).unwrap_or_default()
        ))
    })?;
    let outline = lib.index.sections(key)?;
    let mut picked: Vec<&Section> = Vec::new();
    let find = |want: &str| -> Result<&Section> {
        let w = want.trim().trim_end_matches('.');
        if let Some(n) = w.strip_prefix('#').and_then(|n| n.parse::<usize>().ok()) {
            return outline
                .iter()
                .find(|s| s.ord == n)
                .ok_or_else(|| Error::not_found(format!("no outline entry #{n}")));
        }
        outline
            .iter()
            .find(|s| s.number.as_deref().map(|x| x.trim_end_matches('.')) == Some(w))
            .or_else(|| outline.iter().find(|s| s.heading.eq_ignore_ascii_case(w)))
            .ok_or_else(|| {
                Error::not_found(format!(
                    "no section '{want}' in {key}; see `stacks show {key}` for the outline"
                ))
            })
    };
    for s in &opts.sections {
        for part in s.split(',').filter(|p| !p.trim().is_empty()) {
            picked.push(find(part)?);
        }
    }
    if let Some(h) = &opts.heading {
        let hl = h.to_lowercase();
        let s = outline
            .iter()
            .find(|s| s.heading.to_lowercase() == hl)
            .or_else(|| {
                outline
                    .iter()
                    .find(|s| s.heading.to_lowercase().contains(&hl))
            })
            .ok_or_else(|| Error::not_found(format!("no heading matching '{h}' in {key}")))?;
        picked.push(s);
    }
    if let Some((a, b)) = opts.range {
        let r: Vec<&Section> = outline
            .iter()
            .filter(|s| s.ord >= a && s.ord <= b)
            .collect();
        if r.is_empty() {
            return Err(Error::not_found(format!(
                "no outline entries in range {a}..{b}"
            )));
        }
        // Contiguous span: from the first entry to the start of the entry after the range.
        let start = r[0].start;
        let last = r[r.len() - 1].ord;
        let end = outline
            .iter()
            .find(|x| x.ord == last + 1)
            .map(|x| x.start)
            .unwrap_or(text.len())
            .max(start);
        let t = text[start..end].to_string();
        return Ok(ReadResult {
            id: key.into(),
            sections: r.iter().map(|s| s.heading.clone()).collect(),
            tokens: estimate_tokens(&t),
            text: t,
        });
    }
    let out = if let Some((a, b)) = opts.lines {
        text.lines()
            .skip(a.saturating_sub(1))
            .take(b.saturating_sub(a) + 1)
            .collect::<Vec<_>>()
            .join("\n")
    } else if picked.is_empty() {
        if opts.with_frontmatter {
            text.clone()
        } else {
            text[body_start(&text)..].to_string()
        }
    } else {
        picked
            .iter()
            .map(|s| text[s.start..s.end].trim_end().to_string())
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    Ok(ReadResult {
        id: key.into(),
        sections: picked.iter().map(|s| s.heading.clone()).collect(),
        tokens: estimate_tokens(&out),
        text: out,
    })
}

// ---------------- tags ----------------

pub fn tag(lib: &mut Library, key: &str, add: &[String], remove: &[String]) -> Result<Vec<String>> {
    let mut m = lib.load(key)?;
    for t in add {
        let t = validate_tag(t)?;
        if !m.stacks.tags.contains(&t) {
            m.stacks.tags.push(t);
        }
    }
    for t in remove {
        let before = m.stacks.tags.len();
        // Removing "status" also removes "status/..." children.
        m.stacks
            .tags
            .retain(|x| x != t && !x.starts_with(&format!("{t}/")));
        if m.stacks.tags.len() == before {
            return Err(Error::not_found(format!("{key} has no tag '{t}'")));
        }
    }
    lib.save(&m)?;
    Ok(m.stacks.tags)
}

// ---------------- notes ----------------

pub fn notes_append(lib: &mut Library, key: &str, text: &str) -> Result<String> {
    lib.load(key)?;
    let p = lib.notes_path(key);
    let mut cur = std::fs::read_to_string(&p).unwrap_or_default();
    if !cur.is_empty() && !cur.ends_with("\n\n") {
        cur.push_str(if cur.ends_with('\n') { "\n" } else { "\n\n" });
    }
    cur.push_str(text.trim_end());
    cur.push('\n');
    atomic_write(&p, cur.as_bytes())?;
    lib.reindex_item(key)?;
    Ok(cur)
}

pub fn notes_set(lib: &mut Library, key: &str, text: &str) -> Result<()> {
    lib.load(key)?;
    atomic_write(&lib.notes_path(key), text.as_bytes())?;
    lib.reindex_item(key)
}

// ---------------- set ----------------

const STRING_FIELDS: &[&str] = &[
    "title",
    "title-short",
    "container-title",
    "volume",
    "issue",
    "page",
    "number",
    "publisher",
    "URL",
    "ISSN",
    "ISBN",
    "language",
    "abstract",
    "type",
];

/// Set (or with `value = None`, unset) a metadata field.
pub fn set_field(lib: &mut Library, key: &str, field: &str, value: Option<&str>) -> Result<Meta> {
    let mut m = lib.load(key)?;
    let f = field
        .strip_prefix("stacks.")
        .map(|s| (true, s))
        .unwrap_or((false, field));
    match (f, value) {
        ((_, "id"), _) | ((true, "files"), _) | ((true, "conversion"), _) => {
            return Err(Error::invalid(format!(
                "'{field}' can't be set directly (use rename/attach/reconvert)"
            )));
        }
        ((_, "tags"), _) => return Err(Error::invalid("use `stacks tag add|rm` for tags")),
        ((_, "kind"), Some(v)) => m.stacks.kind = Kind::parse(v)?,
        ((_, "needs_review"), v) => {
            m.stacks.needs_review = match v.unwrap_or("false") {
                "true" | "yes" | "1" => true,
                "false" | "no" | "0" => false,
                other => {
                    return Err(Error::invalid(format!(
                        "needs_review must be true/false, got '{other}'"
                    )))
                }
            }
        }
        ((true, "doi"), v) | ((false, "DOI"), v) | ((false, "doi"), v) => {
            let d = match v {
                Some(v) => Some(
                    crate::ident::normalize_doi(v)
                        .ok_or_else(|| Error::invalid(format!("'{v}' is not a DOI")))?,
                ),
                None => None,
            };
            m.doi = d.clone();
            m.stacks.identifiers.doi = d.filter(|d| crate::ident::arxiv_from_doi(d).is_none());
        }
        ((true, "arxiv"), v) => {
            m.stacks.identifiers.arxiv = match v {
                Some(v) => Some(
                    crate::ident::parse_arxiv(v)
                        .ok_or_else(|| Error::invalid(format!("'{v}' is not an arXiv id")))?
                        .0,
                ),
                None => None,
            }
        }
        ((false, "issued"), v) | ((false, "year"), v) | ((false, "date"), v) => {
            m.issued = match v {
                Some(v) => Some(CslDate::parse(v).ok_or_else(|| {
                    Error::invalid(format!("bad date '{v}' (use YYYY, YYYY-MM or YYYY-MM-DD)"))
                })?),
                None => None,
            }
        }
        ((false, k @ ("author" | "editor")), v) => {
            let names: Vec<Name> = v
                .map(|v| {
                    v.split(';')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(Name::parse)
                        .collect()
                })
                .unwrap_or_default();
            if k == "author" {
                m.author = names;
            } else {
                m.editor = names;
            }
        }
        ((false, k), v) if STRING_FIELDS.contains(&k) => {
            let v = v.map(|s| s.to_string());
            match k {
                "title" => m.title = v.ok_or_else(|| Error::invalid("title can't be empty"))?,
                "type" => m.csl_type = v.ok_or_else(|| Error::invalid("type can't be empty"))?,
                "title-short" => m.title_short = v,
                "container-title" => m.container_title = v,
                "volume" => m.volume = v,
                "issue" => m.issue = v,
                "page" => m.page = v,
                "number" => m.number = v,
                "publisher" => m.publisher = v,
                "URL" => m.url = v,
                "ISSN" => m.issn = v,
                "ISBN" => m.isbn = v,
                "language" => m.language = v,
                "abstract" => m.abstract_ = v,
                _ => unreachable!(),
            }
        }
        ((false, k), v) => {
            if k.is_empty() || k.contains(['.', ' ']) {
                return Err(Error::invalid(format!("unknown field '{field}'")));
            }
            match v {
                Some(v) => {
                    m.extra
                        .insert(k.to_string(), toml::Value::String(v.to_string()));
                }
                None => {
                    m.extra.remove(k);
                }
            }
        }
        ((true, k), _) => return Err(Error::invalid(format!("unknown field 'stacks.{k}'"))),
    }
    lib.save(&m)?;
    Ok(m)
}

// ---------------- rename ----------------

#[derive(Debug, Serialize)]
pub struct RenameResult {
    pub old: String,
    pub new: String,
    pub dir: std::path::PathBuf,
}

/// Rename an item's citekey: moves the folder, updates meta.toml, content.md's frontmatter,
/// the index and any job records.
pub fn rename(lib: &mut Library, old: &str, new: &str) -> Result<RenameResult> {
    crate::citekey::validate(new)?;
    if old == new {
        return Err(Error::invalid("new citekey is the same as the old one"));
    }
    if !lib.item_exists(old) {
        return Err(Error::not_found(format!("no item '{old}'")));
    }
    if lib.taken(new) {
        return Err(Error::conflict(format!("citekey '{new}' already exists")));
    }
    if lib.index.job_running(old)? {
        return Err(Error::conflict(format!(
            "{old} is being converted right now; retry when `stacks jobs` shows it finished"
        )));
    }
    std::fs::rename(lib.item_dir(old), lib.item_dir(new))?;
    lib.index.remove(old)?;
    lib.index.rename_jobs(old, new)?;
    let m = lib.load(new)?; // folder name is authoritative for the id
    let content = lib.content_path(new);
    if let Ok(text) = std::fs::read_to_string(&content) {
        let fm_end = body_start(&text);
        let old_line = format!("id = \"{old}\"");
        if let Some(pos) = text[..fm_end].find(&old_line) {
            let mut t = text.clone();
            t.replace_range(pos..pos + old_line.len(), &format!("id = \"{new}\""));
            atomic_write(&content, t.as_bytes())?;
        }
    }
    lib.save(&m)?;
    Ok(RenameResult {
        old: old.into(),
        new: new.into(),
        dir: lib.item_dir(new),
    })
}

// ---------------- reconvert / reindex ----------------

pub fn reconvert(lib: &mut Library, keys: &[String]) -> Result<Vec<(String, i64)>> {
    let mut out = Vec::new();
    for k in keys {
        let mut m = lib.load(k)?;
        if crate::convert::plans(lib, &m).is_empty() {
            return Err(Error::invalid(format!(
                "{k}: nothing to convert (no original or source file)"
            )));
        }
        m.stacks.conversion.status = ConvStatus::Pending;
        lib.save(&m)?;
        out.push((k.clone(), lib.index.enqueue(k, "convert")?));
    }
    Ok(out)
}

#[derive(Debug, Serialize)]
pub struct ReindexReport {
    pub items: usize,
    pub errors: Vec<(String, String)>,
    pub requeued: Vec<String>,
}

/// Rebuild the index; re-enqueue items that should have content but don't.
pub fn reindex(lib: &mut Library) -> Result<ReindexReport> {
    let rep = lib.reindex_all()?;
    let mut requeued = Vec::new();
    for id in lib.index.all_ids()? {
        let m = match lib.load(&id) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let missing = !lib.content_path(&id).is_file();
        let st = m.stacks.conversion.status;
        let wants = matches!(st, ConvStatus::Pending | ConvStatus::Running)
            || (missing && st == ConvStatus::Done);
        if wants && !crate::convert::plans(lib, &m).is_empty() {
            lib.index.enqueue(&id, "convert")?;
            requeued.push(id);
        }
    }
    Ok(ReindexReport {
        items: lib.index.all_ids()?.len(),
        errors: rep.errors,
        requeued,
    })
}

// ---------------- doctor ----------------

#[derive(Debug, Serialize)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

pub fn doctor(lib: &mut Library) -> Result<Vec<Check>> {
    let mut checks = Vec::new();
    let mut add = |name: &str, ok: bool, detail: String| {
        checks.push(Check {
            name: name.into(),
            ok,
            detail,
        })
    };

    let c = lib.config.converters.clone();
    for (name, cmd) in [
        ("pdf", &c.pdf),
        ("html", &c.html),
        ("arxiv-html", &c.arxiv_html),
    ] {
        match cmd.first() {
            None => add(&format!("converter:{name}"), false, "not configured".into()),
            Some(first) => {
                let p = resolve_command(&lib.root, first);
                match which(&p) {
                    Some(found) => add(
                        &format!("converter:{name}"),
                        true,
                        found.display().to_string(),
                    ),
                    None => add(
                        &format!("converter:{name}"),
                        false,
                        format!("{first} not found"),
                    ),
                }
            }
        }
    }
    let uses = |s: &str| {
        c.pdf
            .iter()
            .chain(&c.html)
            .chain(&c.arxiv_html)
            .any(|x| x.contains(s))
    };
    if uses("mineru") {
        let env_path = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let (ok, detail) = if let Some(bin) = env_path("STACKS_MINERU") {
            let ok = std::path::Path::new(&bin).is_file();
            (
                ok,
                format!("STACKS_MINERU={bin}{}", if ok { "" } else { " (missing)" }),
            )
        } else if let Some(proj) = env_path("STACKS_MINERU_PROJECT") {
            let proj = std::path::PathBuf::from(proj);
            let has_proj = proj.join("pyproject.toml").is_file();
            let has_uv = which(std::path::Path::new("uv")).is_some();
            let synced = proj.join(".venv/bin/mineru-kit").is_file();
            let note = match (has_proj, has_uv, synced) {
                (false, _, _) => " (no pyproject.toml)",
                (_, false, _) => " (uv not on PATH)",
                (_, _, false) => " (not synced yet; first conversion runs `uv sync`)",
                _ => "",
            };
            (
                has_proj && has_uv,
                format!("{} via uv{note}", proj.display()),
            )
        } else {
            match which(std::path::Path::new("mineru-kit")) {
                Some(p) => (true, p.display().to_string()),
                None => (
                    false,
                    "not found (set STACKS_MINERU_PROJECT=<stacks repo>/tools/mineru, or use `nix develop`)"
                        .into(),
                ),
            }
        };
        add("tool:mineru", ok, detail);
    }
    if uses("defuddle") {
        let f = which(std::path::Path::new("npx"));
        add(
            "tool:npx",
            f.is_some(),
            f.map(|p| p.display().to_string())
                .unwrap_or("not found (install Node.js)".into()),
        );
    }
    {
        let m = lib.config.tools.monolith.clone();
        let (ok, detail) = if m.trim().is_empty() {
            (
                true,
                "disabled: web pages are stored as raw HTML".to_string(),
            )
        } else {
            match crate::web::monolith_path(&lib.config, &lib.root) {
                Some(p) => (true, p.display().to_string()),
                None => (
                    false,
                    format!(
                        "{m} not found; web pages will be stored as raw HTML (images stay remote)"
                    ),
                ),
            }
        };
        add("tool:monolith", ok, detail);
    }
    for t in [
        lib.config.tools.pdftotext.clone(),
        lib.config.tools.pdfinfo.clone(),
    ] {
        let f = which(std::path::Path::new(&t));
        add(
            &format!("tool:{t}"),
            f.is_some(),
            f.map(|p| p.display().to_string())
                .unwrap_or("not found (poppler); local PDF identifier sniffing disabled".into()),
        );
    }

    // Items.
    let sync = lib.sync()?;
    for (id, e) in &sync.errors {
        add(&format!("item:{id}"), false, format!("meta.toml: {e}"));
    }
    if let Ok(entries) = std::fs::read_dir(lib.items_dir()) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() && !p.join(META_FILE).is_file() {
                add(
                    "orphan",
                    false,
                    format!("{} has no {META_FILE}", p.display()),
                );
            }
        }
    }
    let mut review = Vec::new();
    let mut failed = Vec::new();
    for id in lib.index.all_ids()? {
        let Ok(m) = lib.load(&id) else { continue };
        for f in &m.stacks.files {
            if !lib.item_dir(&id).join(&f.path).is_file() {
                add(
                    &format!("item:{id}"),
                    false,
                    format!("listed file missing: {}", f.path),
                );
            }
        }
        if m.stacks.conversion.status == ConvStatus::Done && !lib.content_path(&id).is_file() {
            add(
                &format!("item:{id}"),
                false,
                "conversion marked done but content.md is missing (run `stacks reindex`)".into(),
            );
        }
        if m.stacks.conversion.status == ConvStatus::Failed {
            failed.push(id.clone());
        }
        if m.stacks.needs_review {
            review.push(id.clone());
        }
    }
    add(
        "conversions",
        failed.is_empty(),
        if failed.is_empty() {
            "no failures".into()
        } else {
            format!(
                "failed: {} (see `stacks jobs`; retry with `stacks reconvert --failed`)",
                failed.join(", ")
            )
        },
    );
    add(
        "needs_review",
        true,
        if review.is_empty() {
            "none".into()
        } else {
            format!(
                "{} item(s) with guessed metadata: {}",
                review.len(),
                review.join(", ")
            )
        },
    );
    let pending = lib.index.pending_jobs()?;
    let running = crate::worker::is_running(lib);
    add(
        "worker",
        pending == 0 || running,
        format!(
            "{pending} queued/running job(s); worker {}",
            if running { "running" } else { "not running" }
        ),
    );
    Ok(checks)
}
