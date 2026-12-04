//! `add` and `attach`: identify the input, dedup, fetch originals, write item folders.

use crate::citekey;
use crate::convert;
use crate::error::Result;
use crate::ident::{self, Input};
use crate::library::{Library, META};
use crate::meta::{Conversion, FileEntry, Kind, Meta, Role, Status};
use crate::page::{self, SnapshotInput};
use crate::remote::{self, Http, Resolved};
use crate::util::{atomic_write, is_http, is_pdf, looks_html, now, safe_file_name, sha256};
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone)]
pub struct AddOptions {
    pub tags: Vec<String>,
    /// Use this citekey instead of a generated one.
    pub key: Option<String>,
    /// A local original for a DOI/URL input: a PDF downloaded by hand, or the HTML of a
    /// login-walled page saved from a browser (metadata is then read from the file).
    pub file: Option<PathBuf>,
    pub no_convert: bool,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum AddStatus {
    /// A new item was created.
    Added,
    /// Matched an existing item; the new file was stored in it.
    Merged,
    /// Matched an existing item; nothing new to store.
    Exists,
}

#[derive(Debug, Serialize)]
pub struct AddResult {
    pub key: String,
    pub status: AddStatus,
    pub title: String,
    pub needs_review: bool,
    /// The item has no stored file yet: a paper still waiting for its PDF.
    pub waiting: bool,
    pub conversion: Conversion,
    pub notes: Vec<String>,
}

impl AddResult {
    fn new(m: &Meta, status: AddStatus, notes: Vec<String>) -> AddResult {
        AddResult {
            key: m.key.clone(),
            status,
            title: m.title.clone(),
            needs_review: m.stacks.needs_review,
            waiting: m.stacks.kind == Kind::Paper && m.stacks.files.is_empty(),
            conversion: m.stacks.conversion.clone(),
            notes,
        }
    }
}

/// What the browser button sends: the address of a tab, and what the tab shows.
#[derive(Debug, Default)]
pub struct Capture {
    pub url: String,
    /// The page as the browser rendered it, so login-walled pages keep their content.
    pub html: Option<String>,
    /// The PDF shown in the tab, downloaded by the browser with the user's logins.
    pub pdf: Option<Vec<u8>>,
    pub tags: Vec<String>,
}

/// A file about to be stored in an item.
struct Original {
    bytes: Vec<u8>,
    ext: &'static str,
    source: Option<String>,
    label: Option<String>,
}

impl Original {
    fn new(bytes: Vec<u8>, ext: &'static str, source: Option<String>) -> Original {
        Original {
            bytes,
            ext,
            source,
            label: None,
        }
    }
}

/// Tags, checked and without repeats. A tag is a `/`-separated path without spaces or commas.
pub fn clean_tags(given: &[String]) -> Result<Vec<String>> {
    let mut tags: Vec<String> = Vec::new();
    for t in given.iter().map(|t| t.trim()) {
        let bad_char = t
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == ',');
        if t.is_empty() || bad_char || t.starts_with('/') || t.ends_with('/') || t.contains("//") {
            return Err(err!(
                InvalidInput,
                "invalid tag '{t}': no spaces/commas; use '/' for hierarchy (e.g. status/to-read)"
            ));
        }
        if !tags.iter().any(|x| x == t) {
            tags.push(t.into());
        }
    }
    Ok(tags)
}

/// The item an input names by identifier, if the index already has it.
fn known(lib: &Library, parsed: &Input) -> Result<Option<String>> {
    match parsed {
        Input::Doi(d) => lib.index.find("doi", d),
        Input::Arxiv { id, .. } => lib.index.find("arxiv", id),
        Input::Pmid(p) => lib.index.find("pmid", p),
        Input::Isbn(i) => lib.index.find("isbn", i),
        Input::Url(u) => Ok(ident::normalize_url(u)
            .map(|u| lib.index.find("url", &u))
            .transpose()?
            .flatten()),
        Input::File(_) => Ok(None),
    }
}

pub fn add(lib: &Library, input: &str, opts: &AddOptions) -> Result<AddResult> {
    let opts = &AddOptions {
        tags: clean_tags(&opts.tags)?,
        ..opts.clone()
    };
    if let Some(k) = &opts.key {
        citekey::validate(k)?;
        if lib.dir(k).exists() {
            return Err(err!(Conflict, "citekey '{k}' already exists"));
        }
    }
    let parsed = ident::detect(input).ok_or_else(|| {
        err!(
            InvalidInput,
            "can't interpret '{input}': expected a DOI, arXiv id/URL, pmid:<id>, ISBN, URL, or existing file"
        )
    })?;
    // Already in the library? Answer without touching the network.
    if opts.file.is_none() {
        if let Some(key) = known(lib, &parsed)? {
            return exists(lib, &key, "already in library".into(), opts);
        }
    }
    let http = Http::new(&lib.config)?;
    let mut notes = Vec::new();
    let file = opts.file.as_deref();
    let local = |f: &Path| local_original(lib, f, &mut notes);
    let (mut res, original) = match (&parsed, file) {
        (Input::File(_), Some(_)) => {
            return Err(err!(
                InvalidInput,
                "--file goes with an identifier or URL, not with a file"
            ))
        }
        (Input::Doi(d), f) => (remote::resolve_doi(&http, d)?, f.map(local).transpose()?),
        (Input::Pmid(p), f) => (remote::resolve_pmid(&http, p)?, f.map(local).transpose()?),
        (Input::Isbn(i), f) => (remote::resolve_isbn(&http, i)?, f.map(local).transpose()?),
        (Input::Arxiv { id, version }, f) => (
            remote::resolve_arxiv(&http, id, version.as_deref())?,
            f.map(local).transpose()?,
        ),
        (Input::File(p), None) => from_file(lib, &http, p, None, &mut notes)?,
        (Input::Url(u), Some(f)) => from_file(lib, &http, f, Some(u), &mut notes)?,
        (Input::Url(u), None) => fetch_url(lib, &http, u, &mut notes)?,
    };
    notes.append(&mut res.notes);
    res.notes = notes;
    let keep_file = file.is_some() || matches!(parsed, Input::File(_));
    finish(lib, &http, input, res, original, keep_file, opts)
}

/// `add` for the browser button. The browser has already loaded the page or PDF, so nothing
/// the user can see is fetched again: a web page is stored as the browser rendered it, a
/// paper's details are read from its page, and a PDF is identified like a local file.
pub fn capture(lib: &Library, c: Capture) -> Result<AddResult> {
    let opts = &AddOptions {
        tags: clean_tags(&c.tags)?,
        ..AddOptions::default()
    };
    let url = c.url.trim();
    if !is_http(url) {
        return Err(err!(
            InvalidInput,
            "can only save http(s) pages, not '{url}'"
        ));
    }
    if c.pdf.as_deref().is_some_and(|p| !is_pdf(p)) {
        return Err(err!(InvalidInput, "the file sent for {url} is not a PDF"));
    }
    let parsed = ident::detect(url).unwrap_or_else(|| Input::Url(url.into()));
    if c.pdf.is_none() {
        if let Some(key) = known(lib, &parsed)? {
            return exists(lib, &key, "already in library".into(), opts);
        }
    }
    let http = Http::new(&lib.config)?;
    let mut notes = Vec::new();
    let pdf = c
        .pdf
        .map(|bytes| Original::new(bytes, "pdf", Some(url.into())));
    let (mut res, original) = match (parsed, c.html, pdf) {
        (Input::Arxiv { id, version }, _, pdf) => {
            (remote::resolve_arxiv(&http, &id, version.as_deref())?, pdf)
        }
        (Input::Doi(d), _, pdf) => (remote::resolve_doi(&http, &d)?, pdf),
        (Input::Pmid(p), _, pdf) => (remote::resolve_pmid(&http, &p)?, pdf),
        (_, Some(html), pdf) => {
            let res = page::resolve_html(&http, &html, Some(url))?;
            if res.meta.stacks.kind == Kind::Paper {
                (res, pdf)
            } else {
                if pdf.is_some() {
                    notes.push("ignored the PDF sent with a page that is not a paper".into());
                }
                let o = Original::new(html.into_bytes(), "html", Some(url.into()));
                (res, Some(fetched_html(lib, o, &mut notes)))
            }
        }
        (_, None, Some(pdf)) => (resolve_pdf_bytes(lib, &http, &pdf.bytes, url)?, Some(pdf)),
        (_, None, None) => fetch_url(lib, &http, url, &mut notes)?,
    };
    notes.append(&mut res.notes);
    res.notes = notes;
    finish(lib, &http, url, res, original, false, opts)
}

/// Run `f` on `bytes` written to a temporary file: poppler reads PDFs from files.
fn with_temp_pdf<T>(lib: &Library, bytes: &[u8], f: impl FnOnce(&Path) -> T) -> Result<T> {
    let name = format!("pdf-{}-{}", std::process::id(), short(&sha256(bytes)));
    let dir = lib.state("tmp").join(name);
    let path = dir.join("document.pdf");
    atomic_write(&path, bytes)?;
    let out = f(&path);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(out)
}

/// Identify PDF bytes downloaded from `url`, whose last part is the title of last resort.
fn resolve_pdf_bytes(lib: &Library, http: &Http, bytes: &[u8], url: &str) -> Result<Resolved> {
    let name = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| {
            Some(
                u.path_segments()?
                    .rev()
                    .find(|s| !s.is_empty())?
                    .to_string(),
            )
        })
        .map(|s| s.trim_end_matches(".pdf").to_string())
        .unwrap_or_else(|| "document".into());
    with_temp_pdf(lib, bytes, |p| remote::resolve_pdf(http, p, &name))
}

/// Metadata and original from a file: a PDF is identified by what is printed in it, a saved
/// page by its tags. `url` is the page address given with `--file`; it is fetched only when a
/// PDF does not identify the paper.
fn from_file(
    lib: &Library,
    http: &Http,
    path: &Path,
    url: Option<&str>,
    notes: &mut Vec<String>,
) -> Result<(Resolved, Option<Original>)> {
    let mut o = local_original(lib, path, notes)?;
    let res = if o.ext == "pdf" {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let res = remote::resolve_pdf(http, path, &name);
        match url.filter(|_| res.meta.stacks.needs_review) {
            Some(u) => paper_page(http, u).unwrap_or(res),
            None => res,
        }
    } else {
        // The file as saved: `local_original` may have replaced it with a snapshot.
        let html = String::from_utf8_lossy(&std::fs::read(path)?).into_owned();
        let mut res = page::resolve_html(http, &html, url)?;
        // The page is already the original; don't store it twice.
        res.fulltext_html = None;
        o.source = res.meta.url.clone().or(o.source);
        res
    };
    if let Some(u) = url {
        o.source = Some(u.into());
    }
    Ok((res, Some(o)))
}

/// Metadata from a paper's page, if `url` is one.
fn paper_page(http: &Http, url: &str) -> Option<Resolved> {
    let r = http
        .get(url, "text/html")
        .ok()
        .filter(|r| looks_html(&r.body))?;
    let html = String::from_utf8_lossy(&r.body);
    let res = page::resolve_html(http, &html, Some(&r.url)).ok()?;
    (res.meta.stacks.kind == Kind::Paper).then_some(res)
}

/// Match what was resolved against the library, then store the file in the matching item or
/// create a new one. `keep_file`: the original is a file the user chose, so it is stored even
/// when the web item already exists.
fn finish(
    lib: &Library,
    http: &Http,
    input: &str,
    res: Resolved,
    original: Option<Original>,
    keep_file: bool,
    opts: &AddOptions,
) -> Result<AddResult> {
    let Some(key) = find_existing(lib, &res.meta, input, original.as_ref())? else {
        return create_item(lib, http, input, res, original, opts);
    };
    // Re-adding a URL doesn't pile up snapshots; a user-supplied file is kept.
    if opts.key.is_some() || (res.meta.stacks.kind == Kind::Web && !keep_file) {
        let note =
            format!("already in library; `stacks attach {key} <url>` stores a fresh snapshot");
        return exists(lib, &key, note, opts);
    }
    merge(lib, &key, original, res)
}

/// The item this duplicates: a paper by DOI, arXiv id, PubMed id, ISBN or title, a web page by address, and
/// anything by an identical file.
fn find_existing(
    lib: &Library,
    m: &Meta,
    input: &str,
    original: Option<&Original>,
) -> Result<Option<String>> {
    let mut found = None;
    if m.stacks.kind == Kind::Paper {
        let (doi, arxiv) = (m.doi.as_deref(), m.stacks.arxiv.as_deref());
        found = lib.index.find_paper(doi, arxiv, &m.title, m.year())?;
        for (scheme, value) in m.catalogue_ids() {
            found = found.or(lib.index.find(scheme, &value)?);
        }
    } else {
        let urls = [m.url.as_deref(), Some(input)].into_iter().flatten();
        for url in urls.filter_map(ident::normalize_url) {
            found = found.or(lib.index.find("url", &url)?);
        }
    }
    match (found, original) {
        (None, Some(o)) => lib.index.find("sha256", &sha256(&o.bytes)),
        (found, _) => Ok(found),
    }
}

/// A new item. A paper without a file gets an open-access PDF when one can be found, and an
/// arXiv paper its HTML rendering. The folder is built in `.stacks/tmp` and moved into place.
fn create_item(
    lib: &Library,
    http: &Http,
    input: &str,
    mut res: Resolved,
    mut original: Option<Original>,
    opts: &AddOptions,
) -> Result<AddResult> {
    if original.is_none() && res.meta.stacks.kind == Kind::Paper {
        let page = Some(input).filter(|u| is_http(u));
        original = download_pdf(http, &res.pdf_urls, page, &mut res.notes);
        if original.is_none() {
            res.notes.push(
                "no open-access PDF found; attach one later with `stacks attach <key> <file>`"
                    .into(),
            );
        }
    }
    let source = res.meta.stacks.arxiv.as_deref().and_then(|ax| {
        let s = remote::fetch_arxiv_html(http, ax, res.arxiv_version.as_deref());
        if s.is_none() {
            res.notes
                .push("no arXiv HTML rendering available; will convert the PDF".into());
        }
        s
    });
    let page = res.fulltext_html.take().filter(|_| source.is_none());
    if page.is_some() {
        res.notes
            .push("kept the page as the paper's full text; it is converted before any PDF".into());
    }

    let mut meta = res.meta;
    meta.key = match &opts.key {
        Some(k) => k.clone(),
        None => citekey::unique_key(&citekey::base_key(&meta), |k| lib.dir(k).exists()),
    };
    meta.stacks.tags = opts.tags.clone();
    meta.stacks.added = now();
    meta.stacks.source = Some(input.into());

    let stage = lib
        .state("tmp")
        .join(format!("add-{}-{}", std::process::id(), meta.key));
    if stage.exists() {
        std::fs::remove_dir_all(&stage)?;
    }
    let primary = original.map(|o| {
        let path = format!("original.{}", o.ext);
        (path, o.bytes, Role::Primary, o.label, o.source)
    });
    let source = source.map(|(html, url)| {
        let label = Some("arxiv-html".into());
        (
            "source/arxiv.html".into(),
            html,
            Role::Source,
            label,
            Some(url),
        )
    });
    let page = page.map(|(html, url)| {
        let label = Some(convert::FULLTEXT_LABEL.into());
        (
            "source/page.html".into(),
            html.into_bytes(),
            Role::Source,
            label,
            Some(url),
        )
    });
    for (path, bytes, role, label, source) in primary.into_iter().chain(source).chain(page) {
        atomic_write(&stage.join(&path), &bytes)?;
        meta.stacks.files.push(FileEntry {
            sha256: sha256(&bytes),
            path,
            role,
            label,
            source,
        });
    }
    if !opts.no_convert && !meta.stacks.files.is_empty() {
        meta.stacks.conversion.status = Status::Pending;
    }
    atomic_write(&stage.join(META), meta.to_toml().as_bytes())?;
    let dir = lib.dir(&meta.key);
    if dir.exists() {
        std::fs::remove_dir_all(&stage)?;
        return Err(err!(
            Conflict,
            "citekey '{}' was taken concurrently; retry",
            meta.key
        ));
    }
    std::fs::rename(&stage, &dir)?;
    lib.reindex(&meta.key)?;
    Ok(AddResult::new(&meta, AddStatus::Added, res.notes))
}

/// The input is already in the library as `key`. That is an error with `--key`, which only
/// names new items.
fn exists(lib: &Library, key: &str, note: String, opts: &AddOptions) -> Result<AddResult> {
    if opts.key.is_some() {
        return Err(err!(
            Conflict,
            "already in the library as '{key}'; --key only names new items (see `stacks rename`)"
        ));
    }
    Ok(AddResult::new(
        &lib.load(key)?,
        AddStatus::Exists,
        vec![note],
    ))
}

/// GET a PDF or an HTML page, as given.
fn get_document(http: &Http, url: &str) -> Result<Original> {
    let r = http.get(url, "*/*")?;
    if is_pdf(&r.body) {
        return Ok(Original::new(r.body, "pdf", Some(r.url)));
    }
    if r.content_type.contains("pdf") {
        return Err(err!(InvalidInput, "{url}: claims to be a PDF but isn't"));
    }
    if !looks_html(&r.body) && !r.content_type.contains("html") {
        return Err(err!(
            InvalidInput,
            "{url}: not an HTML page or PDF ({})",
            r.content_type
        ));
    }
    Ok(Original::new(r.body, "html", Some(r.url)))
}

/// Fetch a URL: a PDF is identified like a local file; an HTML page is resolved, and kept as
/// a snapshot unless it turns out to describe a paper (whose PDF is fetched later).
fn fetch_url(
    lib: &Library,
    http: &Http,
    url: &str,
    notes: &mut Vec<String>,
) -> Result<(Resolved, Option<Original>)> {
    let o = get_document(http, url)?;
    let at = o.source.clone().unwrap_or_default();
    if o.ext == "pdf" {
        return Ok((resolve_pdf_bytes(lib, http, &o.bytes, &at)?, Some(o)));
    }
    let html = String::from_utf8_lossy(&o.bytes).into_owned();
    let res = page::resolve_html(http, &html, Some(&at))?;
    if res.meta.stacks.kind == Kind::Paper {
        return Ok((res, None));
    }
    if page::looks_empty(&html) {
        notes.push(
            "the page has very little text (login wall or JS-rendered?); save it from your browser \
             and re-add with `stacks add <url> --file page.html`"
                .into(),
        );
    }
    Ok((res, Some(fetched_html(lib, o, notes))))
}

/// A PDF or HTML file on disk. Saved web pages are run through monolith to inline their
/// assets, unless they already are single-file snapshots.
fn local_original(lib: &Library, path: &Path, notes: &mut Vec<String>) -> Result<Original> {
    let bytes = std::fs::read(path).map_err(|e| err!(Io, "{}: {e}", path.display()))?;
    let mut o = Original::new(bytes, "pdf", Some(path.display().to_string()));
    if is_pdf(&o.bytes) {
        return Ok(o);
    }
    if !looks_html(&o.bytes) {
        return Err(err!(
            InvalidInput,
            "{}: not a PDF or HTML file",
            path.display()
        ));
    }
    o.ext = "html";
    if !page::is_single_file(&String::from_utf8_lossy(&o.bytes)) && page::monolith(lib).is_some() {
        match page::snapshot(lib, SnapshotInput::File(path)) {
            Ok(snap) => {
                o.bytes = snap;
                o.label = Some("snapshot".into());
            }
            Err(e) => notes.push(format!("stored the file as-is ({})", e.message)),
        }
    }
    Ok(o)
}

/// Fetched HTML with its assets inlined (labelled "snapshot"), else as it is.
fn fetched_html(lib: &Library, mut o: Original, notes: &mut Vec<String>) -> Original {
    if page::monolith(lib).is_none() {
        notes.push("monolith not installed: stored raw HTML (images stay remote)".into());
        return o;
    }
    let base = o.source.clone().unwrap_or_default();
    let input = SnapshotInput::Html {
        html: &o.bytes,
        base: &base,
    };
    match page::snapshot(lib, input) {
        Ok(snap) => {
            o.bytes = snap;
            o.label = Some("snapshot".into());
        }
        Err(e) => notes.push(format!("snapshot failed, stored raw HTML ({})", e.message)),
    }
    o
}

/// The first candidate URL that really serves a PDF. The candidates come from the paper's page
/// (`page`, when it was added by address) and from lookup services, not from the user.
fn download_pdf(
    http: &Http,
    urls: &[(String, String)],
    page: Option<&str>,
    notes: &mut Vec<String>,
) -> Option<Original> {
    for (url, label) in urls {
        match http.get_found(url, "application/pdf", page) {
            Ok(r) if is_pdf(&r.body) => {
                let mut o = Original::new(r.body, "pdf", Some(r.url));
                o.label = Some(label.clone());
                return Some(o);
            }
            Ok(_) => notes.push(format!(
                "{url}: not a PDF (likely a landing page or paywall)"
            )),
            Err(e) => notes.push(format!("{url}: {}", e.message)),
        }
    }
    None
}

/// Store a newly found file in an existing item. Identifiers learned along the way are filled
/// in.
fn merge(lib: &Library, key: &str, original: Option<Original>, res: Resolved) -> Result<AddResult> {
    let mut meta = lib.load(key)?;
    let mut notes = res.notes;
    meta.stacks.arxiv = meta.stacks.arxiv.or(res.meta.stacks.arxiv);
    // Prefer a published DOI over none or arXiv's.
    let replaceable = |d: &str| ident::arxiv_from_doi(d).is_some();
    if meta.doi.as_deref().is_none_or(replaceable) {
        meta.doi = res.meta.doi.or(meta.doi);
    }
    let status = match original {
        None => {
            notes.push(format!("duplicate of existing item {key}"));
            AddStatus::Exists
        }
        Some(o) => match store_file(lib, &mut meta, o, false)? {
            (_, false) => {
                notes.push(format!("identical file already stored in {key}"));
                AddStatus::Exists
            }
            (f, true) => {
                let path = f.path;
                notes.push(format!(
                    "matched existing item {key}; stored the file as {path}"
                ));
                AddStatus::Merged
            }
        },
    };
    lib.save(&meta)?;
    Ok(AddResult::new(&meta, status, notes))
}

/// Write a file into an item and record it in `meta` (the caller saves): as the primary when
/// `primary` or when the item has none, else under `versions/`. A new primary demotes the old
/// one to `versions/` and queues conversion unless a structured source (arXiv HTML) takes
/// precedence. An identical file already stored is not stored again: then its entry and
/// `false` are returned.
fn store_file(
    lib: &Library,
    meta: &mut Meta,
    o: Original,
    primary: bool,
) -> Result<(FileEntry, bool)> {
    let sha = sha256(&o.bytes);
    if let Some(f) = meta.stacks.files.iter().find(|f| f.sha256 == sha) {
        return Ok((f.clone(), false));
    }
    let dir = lib.dir(&meta.key);
    let primary = primary || meta.primary().is_none();
    let path = if primary {
        let conversion = &mut meta.stacks.conversion;
        if let Some(old) = meta
            .stacks
            .files
            .iter_mut()
            .find(|f| f.role == Role::Primary)
        {
            let ext = Path::new(&old.path)
                .extension()
                .map_or("bin".into(), |e| e.to_string_lossy());
            let name = old
                .label
                .clone()
                .unwrap_or_else(|| format!("previous-{}", short(&old.sha256)));
            let moved = free_path(&dir, &name, &ext);
            std::fs::create_dir_all(dir.join("versions"))?;
            std::fs::rename(dir.join(&old.path), dir.join(&moved))?;
            if conversion.from.as_ref() == Some(&old.path) {
                conversion.from = Some(moved.clone());
            }
            old.path = moved;
            old.role = Role::Version;
        }
        format!("original.{}", o.ext)
    } else {
        let name = o
            .label
            .clone()
            .unwrap_or_else(|| format!("version-{}", short(&sha)));
        free_path(&dir, &name, o.ext)
    };
    atomic_write(&dir.join(&path), &o.bytes)?;
    let entry = FileEntry {
        path,
        role: if primary {
            Role::Primary
        } else {
            Role::Version
        },
        sha256: sha,
        label: o.label,
        source: o.source,
    };
    meta.stacks.files.push(entry.clone());
    if primary && !meta.has_source() {
        meta.stacks.conversion.status = Status::Pending;
    }
    Ok((entry, true))
}

fn short(sha: &str) -> &str {
    crate::util::head(sha, 8)
}

/// `versions/<name>.<ext>`, or `versions/<name>-2.<ext>`, ... if taken.
fn free_path(dir: &Path, name: &str, ext: &str) -> String {
    let name = safe_file_name(name);
    (1..)
        .map(|n| match n {
            1 => format!("versions/{name}.{ext}"),
            _ => format!("versions/{name}-{n}.{ext}"),
        })
        .find(|p| !dir.join(p).exists())
        .unwrap()
}

#[derive(Debug, Serialize)]
pub struct AttachResult {
    pub key: String,
    pub path: String,
    pub role: Role,
    /// The identical file was already stored.
    pub unchanged: bool,
    pub conversion: Conversion,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// `stacks attach <key> <file|url>`: store a file or a fresh download/snapshot in an item.
pub fn attach(
    lib: &Library,
    key: &str,
    what: &str,
    label: Option<String>,
    primary: bool,
) -> Result<AttachResult> {
    lib.load(key)?;
    let mut notes = Vec::new();
    let mut o = if Path::new(what).is_file() {
        local_original(lib, Path::new(what), &mut notes)?
    } else if is_http(what) {
        let o = get_document(&Http::new(&lib.config)?, what)?;
        if o.ext == "pdf" {
            o
        } else {
            let mut o = fetched_html(lib, o, &mut notes);
            let date = chrono::Utc::now().format("%Y%m%d");
            o.label = o.label.map(|_| format!("snapshot-{date}"));
            o
        }
    } else {
        return Err(err!(
            NotFound,
            "'{what}' is neither an existing file nor a URL"
        ));
    };
    o.label = label.or(o.label);
    attach_original(lib, key, o, primary, notes)
}

/// `attach` for a PDF the browser downloaded. With `check_title`, a PDF whose first pages do
/// not show the item's title is refused: the browser button guesses which link is the PDF.
pub fn attach_pdf(
    lib: &Library,
    key: &str,
    bytes: Vec<u8>,
    source: Option<String>,
    check_title: bool,
) -> Result<AttachResult> {
    let title = lib.load(key)?.title;
    if !is_pdf(&bytes) {
        return Err(err!(InvalidInput, "the file sent for {key} is not a PDF"));
    }
    if check_title
        && with_temp_pdf(lib, &bytes, |p| remote::pdf_has_title(p, &title))? == Some(false)
    {
        return Err(err!(
            Conflict,
            "this PDF does not look like '{title}': its first pages do not show that title"
        ));
    }
    let o = Original::new(bytes, "pdf", source);
    attach_original(lib, key, o, false, Vec::new())
}

fn attach_original(
    lib: &Library,
    key: &str,
    o: Original,
    primary: bool,
    notes: Vec<String>,
) -> Result<AttachResult> {
    // Load only now: a download may have taken a while and the worker may have written.
    let mut meta = lib.load(key)?;
    let (f, stored) = store_file(lib, &mut meta, o, primary)?;
    if stored {
        lib.save(&meta)?;
    }
    Ok(AttachResult {
        key: key.into(),
        path: f.path,
        role: f.role,
        unchanged: !stored,
        conversion: meta.stacks.conversion,
        notes,
    })
}
