//! `add` and `attach`: resolve input, dedup, fetch originals, write item folders.

use crate::citekey;
use crate::error::{Error, Result};
use crate::fsutil::{
    atomic_copy, atomic_write, is_pdf, now_rfc3339, safe_file_name, sha256_bytes, sha256_file,
};
use crate::ident::{self, Input};
use crate::library::Library;
use crate::meta::{ConvStatus, CslDate, FileEntry, Kind, Meta, Name, Role};
use crate::resolve::{self, Http, Resolved};
use crate::web;
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone)]
pub struct AddOptions {
    pub tags: Vec<String>,
    pub no_convert: bool,
    pub key: Option<String>,
    /// User-supplied original (e.g. a PDF saved from a paywalled site) for a DOI/URL input.
    pub file: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AddStatus {
    /// New item created.
    Added,
    /// Matched an existing item; the new file was attached as a version.
    Merged,
    /// Matched an existing item; nothing new to store.
    Exists,
}

#[derive(Debug, Serialize)]
pub struct AddResult {
    pub id: String,
    pub status: AddStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job: Option<i64>,
    pub needs_review: bool,
    pub notes: Vec<String>,
    pub title: String,
}

/// A file to store: local path (copied) or downloaded bytes.
enum Blob {
    Local(PathBuf),
    Bytes(Vec<u8>),
}

impl Blob {
    fn sha(&self) -> Result<String> {
        match self {
            Blob::Local(p) => sha256_file(p),
            Blob::Bytes(b) => Ok(sha256_bytes(b)),
        }
    }
    fn write_to(&self, dst: &Path) -> Result<()> {
        match self {
            Blob::Local(p) => atomic_copy(p, dst),
            Blob::Bytes(b) => atomic_write(dst, b),
        }
    }
    fn is_pdf(&self) -> bool {
        match self {
            Blob::Local(p) => std::fs::read(p).map(|b| is_pdf(&b)).unwrap_or(false),
            Blob::Bytes(b) => is_pdf(b),
        }
    }
}

struct Original {
    blob: Blob,
    ext: &'static str,
    source: Option<String>,
    label: Option<String>,
}

pub fn validate_tag(t: &str) -> Result<String> {
    let t = t.trim();
    let ok = !t.is_empty()
        && !t
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == ',')
        && !t.starts_with('/')
        && !t.ends_with('/')
        && !t.contains("//");
    if ok {
        Ok(t.to_string())
    } else {
        Err(Error::invalid(format!(
            "invalid tag '{t}': no spaces/commas; use '/' for hierarchy (e.g. status/to-read)"
        )))
    }
}

fn file_original(path: &Path, source: Option<String>) -> Result<Original> {
    let head = std::fs::read(path)?;
    let ext = if is_pdf(&head) {
        "pdf"
    } else if looks_html(&head) {
        "html"
    } else {
        return Err(Error::invalid(format!(
            "{}: not a PDF or HTML file",
            path.display()
        )));
    };
    Ok(Original {
        blob: Blob::Local(path.to_path_buf()),
        ext,
        source: source.or_else(|| Some(path.display().to_string())),
        label: None,
    })
}

fn looks_html(b: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&b[..b.len().min(4096)]).to_lowercase();
    head.contains("<html") || head.contains("<!doctype html") || head.contains("<head")
}

/// A saved web page on disk: inline its local assets with monolith unless it already is a
/// single-file snapshot (SingleFile, monolith) or monolith is unavailable.
fn html_original_from_file(
    lib: &Library,
    path: &Path,
    source: Option<String>,
    notes: &mut Vec<String>,
) -> Result<Original> {
    let mut o = file_original(path, source)?;
    if o.ext != "html" {
        return Ok(o);
    }
    let text = String::from_utf8_lossy(&std::fs::read(path)?).to_string();
    if !web::is_single_file(&text) && web::monolith_path(&lib.config, &lib.root).is_some() {
        match web::snapshot(&lib.config, &lib.root, web::SnapInput::File(path)) {
            Ok(b) => {
                o.blob = Blob::Bytes(b);
                o.label = Some("snapshot".into());
            }
            Err(e) => notes.push(format!("stored the file as-is ({})", e.message)),
        }
    }
    Ok(o)
}

/// Snapshot fetched HTML (assets inlined); falls back to the raw HTML.
fn html_original_from_fetch(
    lib: &Library,
    body: Vec<u8>,
    final_url: &str,
    notes: &mut Vec<String>,
) -> Original {
    let blob = if web::monolith_path(&lib.config, &lib.root).is_some() {
        match web::snapshot(
            &lib.config,
            &lib.root,
            web::SnapInput::Html {
                html: &body,
                base: final_url,
            },
        ) {
            Ok(b) => Blob::Bytes(b),
            Err(e) => {
                notes.push(format!("snapshot failed, stored raw HTML ({})", e.message));
                Blob::Bytes(body)
            }
        }
    } else {
        notes.push("monolith not installed: stored raw HTML (images stay remote)".into());
        Blob::Bytes(body)
    };
    Original {
        blob,
        ext: "html",
        source: Some(final_url.to_string()),
        label: Some("snapshot".into()),
    }
}

/// Try candidate PDF URLs in order; return the first that really is a PDF.
fn download_pdf(
    http: &Http,
    urls: &[(String, String)],
    notes: &mut Vec<String>,
) -> Option<Original> {
    for (u, label) in urls {
        match http.fetch(u, Some("application/pdf")) {
            Ok((final_url, _, body)) if is_pdf(&body) => {
                return Some(Original {
                    blob: Blob::Bytes(body),
                    ext: "pdf",
                    source: Some(final_url),
                    label: Some(label.clone()),
                })
            }
            Ok(_) => notes.push(format!("{u}: not a PDF (likely a landing page or paywall)")),
            Err(e) => notes.push(format!("{u}: {}", e.message)),
        }
    }
    None
}

pub fn add(lib: &mut Library, input: &str, opts: &AddOptions) -> Result<AddResult> {
    let tags: Vec<String> = opts
        .tags
        .iter()
        .map(|t| validate_tag(t))
        .collect::<Result<_>>()?;
    if let Some(k) = &opts.key {
        citekey::validate(k)?;
        if lib.taken(k) {
            return Err(Error::conflict(format!("citekey '{k}' already exists")));
        }
    }
    let http = Http::new(&lib.config)?;
    let parsed = ident::detect(input).ok_or_else(|| {
        Error::invalid(format!(
            "can't interpret '{input}': expected a DOI, arXiv id/URL, URL, or existing file"
        ))
    })?;

    let mut early_notes = Vec::new();
    let mut user_file = match &opts.file {
        Some(f) => Some(html_original_from_file(lib, f, None, &mut early_notes)?),
        None => None,
    };

    // Fast path: identifier already in the library and nothing new to attach.
    let early = match &parsed {
        Input::Doi(d) => lib.index.find_duplicate(Some(d), None, "", None)?,
        Input::Arxiv { id, .. } => lib.index.find_duplicate(None, Some(id), "", None)?,
        Input::Url(u) => lib.index.find_by_url(u)?,
        _ => None,
    };
    if let (Some(id), None) = (&early, &user_file) {
        let m = lib.load(id)?;
        return Ok(AddResult {
            id: id.clone(),
            status: AddStatus::Exists,
            job: None,
            needs_review: m.stacks.needs_review,
            notes: vec!["already in library".into()],
            title: m.title,
        });
    }

    let mut original: Option<Original> = None;
    let mut res: Resolved = match &parsed {
        Input::File(p) => {
            let o = file_original(p, None)?;
            if o.ext == "html" {
                // A page saved from the browser (e.g. login-walled): metadata from the file.
                let html = String::from_utf8_lossy(&std::fs::read(p)?).to_string();
                let r = resolve_html(&http, lib, &html, None)?;
                original = Some(html_original_from_file(
                    lib,
                    p,
                    r.meta.url.clone(),
                    &mut early_notes,
                )?);
                r
            } else {
                let r = resolve::resolve_pdf(&http, &lib.config, p)?;
                original = Some(o);
                r
            }
        }
        Input::Doi(d) => resolve::resolve_doi(&http, &lib.config, d)?,
        Input::Arxiv { id, version } => {
            resolve::resolve_arxiv(&http, &lib.config, id, version.as_deref())?
        }
        Input::Url(u) => match (&opts.file, &user_file) {
            // URL + saved HTML: don't fetch (it's probably login-walled); read the file.
            (Some(f), Some(o)) if o.ext == "html" => {
                let html = String::from_utf8_lossy(&std::fs::read(f)?).to_string();
                resolve_html(&http, lib, &html, Some(u))?
            }
            _ => resolve_url(&http, lib, u, &mut original)?,
        },
    };
    res.notes.splice(0..0, early_notes);
    if let Some(mut o) = user_file.take() {
        if o.source.is_none() || matches!(parsed, Input::Url(_)) {
            o.source = Some(input.to_string());
        }
        original = Some(o);
    }

    // Dedup against the library.
    let existing = if res.kind == Kind::Paper {
        lib.index.find_duplicate(
            res.doi.as_deref(),
            res.arxiv.as_deref(),
            &res.meta.title,
            res.meta.year(),
        )?
    } else {
        let mut hit = None;
        for u in [res.meta.url.as_deref(), Some(input)].into_iter().flatten() {
            if hit.is_none() {
                hit = lib.index.find_by_url(u)?;
            }
        }
        hit
    };
    if let Some(existing) = existing {
        // Re-adding a URL doesn't pile up snapshots; a user-saved file is kept as a version.
        if res.kind != Kind::Paper && opts.file.is_none() && !matches!(parsed, Input::File(_)) {
            let m = lib.load(&existing)?;
            return Ok(AddResult {
                id: existing.clone(),
                status: AddStatus::Exists,
                job: None,
                needs_review: m.stacks.needs_review,
                notes: vec![format!(
                    "already in library; `stacks attach {existing} <url>` stores a fresh snapshot"
                )],
                title: m.title,
            });
        }
        return merge_into(lib, &existing, original, &mut res, &http);
    }
    if let Some(o) = &original {
        if let Some((id, path)) = lib.index.find_by_sha(&o.blob.sha()?)? {
            return Ok(AddResult {
                id: id.clone(),
                status: AddStatus::Exists,
                job: None,
                needs_review: false,
                notes: vec![format!("identical file already stored as {id}/{path}")],
                title: lib.load(&id).map(|m| m.title).unwrap_or_default(),
            });
        }
    }

    // Fetch the original if we don't have one.
    if original.is_none()
        && res.pdf_urls.is_empty()
        && res.kind == Kind::Paper
        && !matches!(parsed, Input::File(_))
    {
        res.notes.push(
            "no open-access PDF found; attach one later with `stacks attach <key> <file>`".into(),
        );
    }
    if original.is_none() && !res.pdf_urls.is_empty() {
        original = download_pdf(&http, &res.pdf_urls, &mut res.notes);
        if original.is_none() {
            res.notes
                .push("no downloadable PDF found; attach one later with `stacks attach`".into());
        }
    }
    // Structured source (arXiv HTML).
    let mut source: Option<(Vec<u8>, String)> = None;
    if let (Some(ax), true) = (&res.arxiv, lib.config.network.arxiv_html) {
        source = resolve::fetch_arxiv_html(&http, ax, res.arxiv_version.as_deref());
        if source.is_none() {
            res.notes
                .push("no arXiv HTML rendering available; will convert the PDF".into());
        }
    }

    // Build metadata.
    let mut meta = res.meta.clone();
    let key = match &opts.key {
        Some(k) => k.clone(),
        None => {
            let base = citekey::base_key(&meta, &lib.config.citekey.format);
            citekey::unique_key(&base, |k| lib.taken(k))
        }
    };
    meta.stacks.id = key.clone();
    meta.stacks.kind = res.kind;
    meta.stacks.tags = dedup(tags);
    meta.stacks.added = now_rfc3339();
    meta.stacks.source = Some(input.to_string());
    meta.stacks.needs_review = res.needs_review;
    meta.stacks.identifiers.doi = res
        .doi
        .clone()
        .filter(|d| ident::arxiv_from_doi(d).is_none());
    meta.stacks.identifiers.arxiv = res.arxiv.clone();

    // Write into a staging dir, then rename into place.
    let stage = lib
        .tmp_dir()
        .join(format!("add-{}-{key}", std::process::id()));
    if stage.exists() {
        std::fs::remove_dir_all(&stage)?;
    }
    std::fs::create_dir_all(&stage)?;
    let now = now_rfc3339();
    if let Some(o) = &original {
        let rel = format!("original.{}", o.ext);
        o.blob.write_to(&stage.join(&rel))?;
        meta.stacks.files.push(FileEntry {
            path: rel,
            role: Role::Primary,
            sha256: o.blob.sha()?,
            label: o.label.clone(),
            source: o.source.clone(),
            added: Some(now.clone()),
        });
    }
    if let Some((html, base)) = &source {
        let rel = "source/arxiv.html".to_string();
        atomic_write(&stage.join(&rel), html)?;
        meta.stacks.files.push(FileEntry {
            path: rel,
            role: Role::Source,
            sha256: sha256_bytes(html),
            label: Some("arxiv-html".into()),
            source: Some(base.clone()),
            added: Some(now.clone()),
        });
    }
    let convertible = original.is_some() || source.is_some();
    meta.stacks.conversion.status = if convertible && !opts.no_convert {
        ConvStatus::Pending
    } else {
        ConvStatus::None
    };
    atomic_write(
        &stage.join(crate::meta::META_FILE),
        meta.to_toml()?.as_bytes(),
    )?;
    let dst = lib.item_dir(&key);
    if dst.exists() {
        std::fs::remove_dir_all(&stage)?;
        return Err(Error::conflict(format!(
            "citekey '{key}' was taken concurrently; retry"
        )));
    }
    std::fs::rename(&stage, &dst)?;
    lib.reindex_item(&key)?;

    let job = if convertible && !opts.no_convert {
        Some(lib.index.enqueue(&key, "convert")?)
    } else {
        None
    };
    Ok(AddResult {
        id: key,
        status: AddStatus::Added,
        job,
        needs_review: meta.stacks.needs_review,
        notes: res.notes,
        title: meta.title,
    })
}

fn dedup(v: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in v {
        if !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

fn resolve_url(
    http: &Http,
    lib: &Library,
    url: &str,
    original: &mut Option<Original>,
) -> Result<Resolved> {
    let (final_url, ctype, body) = http.fetch(url, None)?;
    if is_pdf(&body) || ctype.contains("application/pdf") {
        if !is_pdf(&body) {
            return Err(Error::invalid(format!(
                "{url}: claims to be a PDF but isn't"
            )));
        }
        let tmp = lib.tmp_dir().join(format!("dl-{}.pdf", std::process::id()));
        atomic_write(&tmp, &body)?;
        let r = resolve::resolve_pdf(http, &lib.config, &tmp);
        let _ = std::fs::remove_file(&tmp);
        *original = Some(Original {
            blob: Blob::Bytes(body),
            ext: "pdf",
            source: Some(final_url),
            label: None,
        });
        return r;
    }
    if !looks_html(&body) && !ctype.contains("html") {
        return Err(Error::invalid(format!(
            "{url}: not an HTML page or PDF ({ctype})"
        )));
    }
    let html = String::from_utf8_lossy(&body).to_string();
    let mut r = resolve_html(http, lib, &html, Some(&final_url))?;
    if r.kind != Kind::Paper {
        if web::looks_empty(&html) {
            r.notes.push(
                "the page has very little text (login wall or JS-rendered?); save it from your \
                 browser and re-add with `stacks add <url> --file page.html`"
                    .into(),
            );
        }
        *original = Some(html_original_from_fetch(
            lib,
            body,
            &final_url,
            &mut r.notes,
        ));
    }
    Ok(r)
}

/// Resolve an HTML document (fetched or saved): scholarly metadata (arXiv id, DOI,
/// citation_* tags) routes to the paper path; anything else becomes a web item / post.
fn resolve_html(http: &Http, lib: &Library, html: &str, url: Option<&str>) -> Result<Resolved> {
    let base = url
        .map(str::to_string)
        .or_else(|| web::saved_from_url(html))
        .unwrap_or_default();
    let pm = resolve::parse_page_meta(html, &base);
    if let Some((id, v)) = pm.arxiv.as_deref().and_then(ident::parse_arxiv) {
        return resolve::resolve_arxiv(http, &lib.config, &id, v.as_deref());
    }
    if let Some(d) = &pm.doi {
        let mut r = match resolve::resolve_doi(http, &lib.config, d) {
            Ok(r) => r,
            Err(e)
                if e.code == crate::error::Code::NotFound
                    || e.code == crate::error::Code::Network =>
            {
                let mut r = page_resolved(&pm, &base);
                r.notes.push(format!("DOI lookup failed: {}", e.message));
                r
            }
            Err(e) => return Err(e),
        };
        if let Some(p) = &pm.pdf_url {
            r.pdf_urls.insert(0, (p.clone(), "publisher".into()));
        }
        return Ok(r);
    }
    if pm.title.is_some() && (!pm.authors.is_empty() || pm.pdf_url.is_some()) {
        let mut r = page_resolved(&pm, &base);
        if let Some(p) = &pm.pdf_url {
            r.add_pdf(p.clone(), "publisher");
        }
        return Ok(r);
    }
    Ok(web::resolve_web(html, url))
}

fn page_resolved(pm: &resolve::PageMeta, url: &str) -> Resolved {
    let mut r = Resolved {
        needs_review: pm.doi.is_none(),
        ..Default::default()
    };
    r.meta.csl_type = if pm.container.is_some() {
        "article-journal".into()
    } else {
        "article".into()
    };
    r.meta.title = pm.title.clone().unwrap_or_default();
    r.meta.author = pm.authors.iter().map(|a| Name::parse(a)).collect();
    r.meta.issued = pm.date.as_deref().and_then(CslDate::parse);
    r.meta.container_title = pm.container.clone();
    r.meta.url = (!url.is_empty()).then(|| url.to_string());
    r.meta.doi = pm.doi.clone();
    r.meta.abstract_ = pm.abstract_.clone();
    r.doi = pm.doi.clone();
    r.notes.push("metadata from page citation_* tags".into());
    r
}

/// Attach the new original to an existing item as a version (or note that it's identical).
fn merge_into(
    lib: &mut Library,
    id: &str,
    original: Option<Original>,
    res: &mut Resolved,
    _http: &Http,
) -> Result<AddResult> {
    let mut meta = lib.load(id)?;
    let mut notes = std::mem::take(&mut res.notes);
    // Fill identifiers we learned.
    if meta.stacks.identifiers.arxiv.is_none() && res.arxiv.is_some() {
        meta.stacks.identifiers.arxiv = res.arxiv.clone();
    }
    if meta.stacks.identifiers.doi.is_none() {
        meta.stacks.identifiers.doi = res
            .doi
            .clone()
            .filter(|d| ident::arxiv_from_doi(d).is_none());
    }
    let Some(o) = original else {
        lib.save(&meta)?;
        notes.push(format!("duplicate of existing item {id}"));
        return Ok(AddResult {
            id: id.into(),
            status: AddStatus::Exists,
            job: None,
            needs_review: meta.stacks.needs_review,
            notes,
            title: meta.title,
        });
    };
    let sha = o.blob.sha()?;
    if meta.stacks.files.iter().any(|f| f.sha256 == sha) {
        lib.save(&meta)?;
        notes.push(format!("identical file already stored in {id}"));
        return Ok(AddResult {
            id: id.into(),
            status: AddStatus::Exists,
            job: None,
            needs_review: meta.stacks.needs_review,
            notes,
            title: meta.title,
        });
    }
    let make_primary = meta.primary_file().is_none();
    let (job, _) = store_file(lib, &mut meta, o, None, make_primary)?;
    notes.push(if make_primary {
        format!("matched existing item {id}; stored file as its original")
    } else {
        format!("matched existing item {id}; stored file as an additional version")
    });
    Ok(AddResult {
        id: id.into(),
        status: AddStatus::Merged,
        job,
        needs_review: meta.stacks.needs_review,
        notes,
        title: meta.title,
    })
}

/// Store a file into an item; returns (job id if conversion enqueued, stored relative path).
fn store_file(
    lib: &mut Library,
    meta: &mut Meta,
    o: Original,
    label: Option<String>,
    primary: bool,
) -> Result<(Option<i64>, String)> {
    let dir = lib.item_dir(&meta.stacks.id);
    let now = now_rfc3339();
    let sha = o.blob.sha()?;
    let label = label.or(o.label.clone());
    let rel = if primary {
        // Demote the current primary to a version.
        if let Some(idx) = meta
            .stacks
            .files
            .iter()
            .position(|f| f.role == Role::Primary)
        {
            let old = meta.stacks.files[idx].clone();
            let ext = Path::new(&old.path)
                .extension()
                .map(|e| e.to_string_lossy().to_string())
                .unwrap_or("bin".into());
            let name = old
                .label
                .clone()
                .unwrap_or_else(|| format!("previous-{}", &old.sha256[..8]));
            let new_rel = unique_rel(&dir, &format!("versions/{}.{ext}", safe_file_name(&name)));
            std::fs::create_dir_all(dir.join("versions"))?;
            std::fs::rename(dir.join(&old.path), dir.join(&new_rel))?;
            meta.stacks.files[idx].path = new_rel;
            meta.stacks.files[idx].role = Role::Version;
        }
        format!("original.{}", o.ext)
    } else {
        let name = label
            .clone()
            .unwrap_or_else(|| format!("version-{}", &sha[..8]));
        unique_rel(
            &dir,
            &format!("versions/{}.{}", safe_file_name(&name), o.ext),
        )
    };
    o.blob.write_to(&dir.join(&rel))?;
    meta.stacks.files.push(FileEntry {
        path: rel.clone(),
        role: if primary {
            Role::Primary
        } else {
            Role::Version
        },
        sha256: sha,
        label,
        source: o.source,
        added: Some(now),
    });
    // Reconvert when the primary changed and there's no structured source taking precedence.
    let mut job = None;
    if primary && meta.source_file().is_none() {
        meta.stacks.conversion.status = ConvStatus::Pending;
        lib.save(meta)?;
        job = Some(lib.index.enqueue(&meta.stacks.id, "convert")?);
    } else {
        lib.save(meta)?;
    }
    Ok((job, rel))
}

fn unique_rel(dir: &Path, rel: &str) -> String {
    if !dir.join(rel).exists() {
        return rel.to_string();
    }
    let p = Path::new(rel);
    let stem = p.file_stem().unwrap().to_string_lossy().to_string();
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let parent = p
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    (2..)
        .map(|n| format!("{parent}/{stem}-{n}{ext}"))
        .find(|r| !dir.join(r).exists())
        .unwrap()
}

#[derive(Debug, Serialize)]
pub struct AttachResult {
    pub id: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    pub path: String,
    pub role: String,
    pub job: Option<i64>,
    pub unchanged: bool,
}

/// `stacks attach <key> <file|url>`
pub fn attach(
    lib: &mut Library,
    key: &str,
    what: &str,
    label: Option<String>,
    primary: bool,
) -> Result<AttachResult> {
    let mut meta = lib.load(key)?;
    let mut notes = Vec::new();
    let o = if Path::new(what).is_file() {
        html_original_from_file(lib, Path::new(what), None, &mut notes)?
    } else if what.starts_with("http://") || what.starts_with("https://") {
        let http = Http::new(&lib.config)?;
        let (final_url, _, body) = http.fetch(what, None)?;
        if is_pdf(&body) {
            Original {
                blob: Blob::Bytes(body),
                ext: "pdf",
                source: Some(final_url),
                label: None,
            }
        } else if looks_html(&body) {
            let mut o = html_original_from_fetch(lib, body, &final_url, &mut notes);
            o.label = Some(format!("snapshot-{}", chrono::Utc::now().format("%Y%m%d")));
            o
        } else {
            return Err(Error::invalid(format!(
                "{what}: not a PDF or HTML document"
            )));
        }
    } else {
        return Err(Error::not_found(format!(
            "'{what}' is neither an existing file nor a URL"
        )));
    };
    let sha = o.blob.sha()?;
    if let Some(f) = meta.stacks.files.iter().find(|f| f.sha256 == sha) {
        return Ok(AttachResult {
            id: key.into(),
            notes,
            path: f.path.clone(),
            role: f.role.as_str().into(),
            job: None,
            unchanged: true,
        });
    }
    let primary = primary || meta.primary_file().is_none();
    if !o.blob.is_pdf() && primary && o.ext == "pdf" {
        return Err(Error::invalid("not a PDF"));
    }
    let (job, rel) = store_file(lib, &mut meta, o, label, primary)?;
    Ok(AttachResult {
        id: key.into(),
        notes,
        path: rel,
        role: if primary {
            "primary".into()
        } else {
            "version".into()
        },
        job,
        unchanged: false,
    })
}
