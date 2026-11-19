//! `add` and `attach`: identify the input, dedup, fetch originals, write item folders.

use crate::citekey;
use crate::error::Result;
use crate::ident::{self, Input};
use crate::library::{Library, META};
use crate::meta::{Conversion, FileEntry, Kind, Meta, Role, Status};
use crate::page::{self, SnapshotInput};
use crate::remote::{self, Http, Resolved};
use crate::util::{atomic_write, is_http, is_pdf, looks_html, now, safe_file_name, sha256};
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Default)]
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
            waiting: m.stacks.files.is_empty(),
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

/// Tags are `/`-separated paths without spaces or commas.
pub fn validate_tag(t: &str) -> Result<String> {
    let t = t.trim();
    let bad_char = t
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == ',');
    if t.is_empty() || bad_char || t.starts_with('/') || t.ends_with('/') || t.contains("//") {
        return Err(err!(
            InvalidInput,
            "invalid tag '{t}': no spaces/commas; use '/' for hierarchy (e.g. status/to-read)"
        ));
    }
    Ok(t.into())
}

/// Validated tags without repeats.
fn clean_tags(given: &[String]) -> Result<Vec<String>> {
    let mut tags: Vec<String> = Vec::new();
    for t in given {
        let t = validate_tag(t)?;
        if !tags.contains(&t) {
            tags.push(t);
        }
    }
    Ok(tags)
}

/// The item an input names by identifier, if the index already has it.
fn known(lib: &Library, parsed: &Input) -> Result<Option<String>> {
    match parsed {
        Input::Doi(d) => lib.index.find("doi", d),
        Input::Arxiv { id, .. } => lib.index.find("arxiv", id),
        Input::Url(u) => Ok(ident::normalize_url(u)
            .map(|u| lib.index.find("url", &u))
            .transpose()?
            .flatten()),
        Input::File(_) => Ok(None),
    }
}

pub fn add(lib: &Library, input: &str, opts: &AddOptions) -> Result<AddResult> {
    let tags = clean_tags(&opts.tags)?;
    if let Some(k) = &opts.key {
        citekey::validate(k)?;
        if lib.dir(k).exists() {
            return Err(err!(Conflict, "citekey '{k}' already exists"));
        }
    }
    let parsed = ident::detect(input).ok_or_else(|| {
        err!(
            InvalidInput,
            "can't interpret '{input}': expected a DOI, arXiv id/URL, URL, or existing file"
        )
    })?;
    let http = Http::new(&lib.config)?;
    let mut notes = Vec::new();
    let user_file = opts
        .file
        .as_deref()
        .map(|f| local_original(lib, f, &mut notes))
        .transpose()?;

    // Already in the library? Answer without touching the network.
    if user_file.is_none() {
        if let Some(key) = known(lib, &parsed)? {
            return exists(lib, &key, "already in library".into());
        }
    }

    let read_html = |p: &Path| -> Result<String> {
        Ok(String::from_utf8_lossy(&std::fs::read(p)?).into_owned())
    };
    let (mut res, mut original) = match &parsed {
        Input::File(p) => {
            let mut o = local_original(lib, p, &mut notes)?;
            let res = if o.ext == "pdf" {
                remote::resolve_pdf(&http, p)?
            } else {
                // A page saved from the browser: metadata and URL come from the file.
                let res = page::resolve_html(&http, &read_html(p)?, None)?;
                o.source = res.meta.url.clone().or(o.source);
                res
            };
            (res, Some(o))
        }
        Input::Doi(d) => (remote::resolve_doi(&http, d)?, None),
        Input::Arxiv { id, version } => {
            (remote::resolve_arxiv(&http, id, version.as_deref())?, None)
        }
        // URL + saved HTML: the page is probably login-walled, so read the file instead.
        Input::Url(u) => match (&opts.file, &user_file) {
            (Some(f), Some(o)) if o.ext == "html" => {
                (page::resolve_html(&http, &read_html(f)?, Some(u))?, None)
            }
            _ => fetch_url(lib, &http, u, &mut notes)?,
        },
    };
    notes.append(&mut res.notes);
    res.notes = notes;
    if let Some(mut f) = user_file {
        if let Input::Url(u) = &parsed {
            f.source = Some(u.clone());
        }
        original = Some(f);
    }
    let keep_file = opts.file.is_some() || matches!(parsed, Input::File(_));
    finish(lib, &http, input, res, original, keep_file, tags, opts)
}

/// `add` for the browser button. The browser has already loaded the page or PDF, so nothing
/// the user can see is fetched again: a web page is stored as the browser rendered it, a
/// paper's details are read from its page, and a PDF is identified like a local file.
pub fn capture(lib: &Library, c: Capture) -> Result<AddResult> {
    let tags = clean_tags(&c.tags)?;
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
            return exists(lib, &key, "already in library".into());
        }
    }
    let http = Http::new(&lib.config)?;
    let mut notes = Vec::new();
    let pdf = c.pdf.map(|bytes| Original {
        bytes,
        ext: "pdf",
        source: Some(url.into()),
        label: None,
    });
    let (mut res, original) = match (parsed, c.html, pdf) {
        (Input::Arxiv { id, version }, _, pdf) => {
            (remote::resolve_arxiv(&http, &id, version.as_deref())?, pdf)
        }
        (Input::Doi(d), _, pdf) => (remote::resolve_doi(&http, &d)?, pdf),
        (_, Some(html), pdf) => {
            let res = page::resolve_html(&http, &html, Some(url))?;
            if res.meta.stacks.kind == Kind::Paper {
                (res, pdf)
            } else {
                if pdf.is_some() {
                    notes.push("ignored the PDF sent with a page that is not a paper".into());
                }
                let o = fetched_html(lib, html.into_bytes(), url, &mut notes);
                (res, Some(o))
            }
        }
        (_, None, Some(pdf)) => (resolve_pdf_bytes(lib, &http, &pdf.bytes, url)?, Some(pdf)),
        (_, None, None) => fetch_url(lib, &http, url, &mut notes)?,
    };
    notes.append(&mut res.notes);
    res.notes = notes;
    finish(
        lib,
        &http,
        url,
        res,
        original,
        false,
        tags,
        &AddOptions::default(),
    )
}

/// Identify PDF bytes. They are written to a file named after the address they came from,
/// since the last resort for a title is the file name.
fn resolve_pdf_bytes(lib: &Library, http: &Http, bytes: &[u8], url: &str) -> Result<Resolved> {
    let dir = lib.state("tmp").join(format!(
        "dl-{}-{}",
        std::process::id(),
        short(&sha256(bytes))
    ));
    let last = url.split(['?', '#']).next().unwrap_or("");
    let last = last.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let stem = safe_file_name(last.trim_end_matches(".pdf"));
    let name = if stem.is_empty() {
        "document".into()
    } else {
        stem
    };
    let tmp = dir.join(format!("{name}.pdf"));
    atomic_write(&tmp, bytes)?;
    let res = remote::resolve_pdf(http, &tmp);
    let _ = std::fs::remove_dir_all(&dir);
    res
}

/// Match what was resolved against the library, then store the file in the matching item or
/// create a new one. `keep_file`: the original is a file the user chose, so it is stored even
/// when the web item already exists.
#[allow(clippy::too_many_arguments)]
fn finish(
    lib: &Library,
    http: &Http,
    input: &str,
    mut res: Resolved,
    mut original: Option<Original>,
    keep_file: bool,
    tags: Vec<String>,
    opts: &AddOptions,
) -> Result<AddResult> {
    // Dedup: papers by DOI / arXiv id / title, web items by URL.
    let m = &res.meta;
    let mut existing = None;
    if m.stacks.kind == Kind::Paper {
        existing = lib.index.find_paper(
            m.doi.as_deref(),
            m.stacks.arxiv.as_deref(),
            &m.title,
            m.year(),
        )?;
    } else {
        for url in [m.url.as_deref(), Some(input)]
            .into_iter()
            .flatten()
            .filter_map(ident::normalize_url)
        {
            existing = existing.or(lib.index.find("url", &url)?);
        }
    }
    if let Some(key) = existing {
        // Re-adding a URL doesn't pile up snapshots; a user-supplied file is kept.
        if m.stacks.kind != Kind::Paper && !keep_file {
            let note =
                format!("already in library; `stacks attach {key} <url>` stores a fresh snapshot");
            return exists(lib, &key, note);
        }
        return merge(lib, &key, original, res);
    }
    if let Some(o) = &original {
        if let Some(key) = lib.index.find("sha256", &sha256(&o.bytes))? {
            return exists(lib, &key, format!("identical file already stored in {key}"));
        }
    }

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

    let mut meta = res.meta;
    meta.key = match &opts.key {
        Some(k) => k.clone(),
        None => citekey::unique_key(&citekey::base_key(&meta, &lib.config.citekey.format), |k| {
            lib.dir(k).exists()
        }),
    };
    meta.stacks.tags = tags;
    meta.stacks.added = now();
    meta.stacks.source = Some(input.into());

    // Build the folder in .stacks/tmp, then move it into place.
    let stage = lib
        .state("tmp")
        .join(format!("add-{}-{}", std::process::id(), meta.key));
    if stage.exists() {
        std::fs::remove_dir_all(&stage)?;
    }
    if let Some(o) = original {
        let path = format!("original.{}", o.ext);
        atomic_write(&stage.join(&path), &o.bytes)?;
        meta.stacks.files.push(FileEntry {
            path,
            role: Role::Primary,
            sha256: sha256(&o.bytes),
            label: o.label,
            source: o.source,
        });
    }
    if let Some((html, url)) = source {
        let path = "source/arxiv.html".to_string();
        atomic_write(&stage.join(&path), &html)?;
        meta.stacks.files.push(FileEntry {
            path,
            role: Role::Source,
            sha256: sha256(&html),
            label: Some("arxiv-html".into()),
            source: Some(url),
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

fn exists(lib: &Library, key: &str, note: String) -> Result<AddResult> {
    Ok(AddResult::new(
        &lib.load(key)?,
        AddStatus::Exists,
        vec![note],
    ))
}

/// Fetch a URL: a PDF is identified like a local file; an HTML page is resolved, and kept as
/// a snapshot unless it turns out to describe a paper (whose PDF is fetched later).
fn fetch_url(
    lib: &Library,
    http: &Http,
    url: &str,
    notes: &mut Vec<String>,
) -> Result<(Resolved, Option<Original>)> {
    let resp = http.get(url, "*/*")?;
    if is_pdf(&resp.body) {
        let res = resolve_pdf_bytes(lib, http, &resp.body, &resp.url);
        let original = Original {
            bytes: resp.body,
            ext: "pdf",
            source: Some(resp.url),
            label: None,
        };
        return Ok((res?, Some(original)));
    }
    if resp.content_type.contains("pdf") {
        return Err(err!(InvalidInput, "{url}: claims to be a PDF but isn't"));
    }
    if !looks_html(&resp.body) && !resp.content_type.contains("html") {
        return Err(err!(
            InvalidInput,
            "{url}: not an HTML page or PDF ({})",
            resp.content_type
        ));
    }
    let html = String::from_utf8_lossy(&resp.body).into_owned();
    let res = page::resolve_html(http, &html, Some(&resp.url))?;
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
    Ok((res, Some(fetched_html(lib, resp.body, &resp.url, notes))))
}

/// A PDF or HTML file on disk. Saved web pages are run through monolith to inline their
/// assets, unless they already are single-file snapshots.
fn local_original(lib: &Library, path: &Path, notes: &mut Vec<String>) -> Result<Original> {
    let bytes = std::fs::read(path).map_err(|e| err!(Io, "{}: {e}", path.display()))?;
    let source = Some(path.display().to_string());
    if is_pdf(&bytes) {
        return Ok(Original {
            bytes,
            ext: "pdf",
            source,
            label: None,
        });
    }
    if !looks_html(&bytes) {
        return Err(err!(
            InvalidInput,
            "{}: not a PDF or HTML file",
            path.display()
        ));
    }
    let mut o = Original {
        bytes,
        ext: "html",
        source,
        label: None,
    };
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

/// A snapshot of fetched HTML (assets inlined), falling back to the raw HTML.
fn fetched_html(lib: &Library, body: Vec<u8>, url: &str, notes: &mut Vec<String>) -> Original {
    let bytes = if page::monolith(lib).is_none() {
        notes.push("monolith not installed: stored raw HTML (images stay remote)".into());
        body
    } else {
        match page::snapshot(
            lib,
            SnapshotInput::Html {
                html: &body,
                base: url,
            },
        ) {
            Ok(snap) => snap,
            Err(e) => {
                notes.push(format!("snapshot failed, stored raw HTML ({})", e.message));
                body
            }
        }
    };
    Original {
        bytes,
        ext: "html",
        source: Some(url.into()),
        label: Some("snapshot".into()),
    }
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
                return Some(Original {
                    bytes: r.body,
                    ext: "pdf",
                    source: Some(r.url),
                    label: Some(label.clone()),
                })
            }
            Ok(_) => notes.push(format!(
                "{url}: not a PDF (likely a landing page or paywall)"
            )),
            Err(e) => notes.push(format!("{url}: {}", e.message)),
        }
    }
    None
}

/// Store a newly found file in an existing item: as its original if it has none, else as an
/// additional version. Identifiers learned along the way are filled in.
fn merge(lib: &Library, key: &str, original: Option<Original>, res: Resolved) -> Result<AddResult> {
    let mut meta = lib.load(key)?;
    let mut notes = res.notes;
    if meta.stacks.arxiv.is_none() {
        meta.stacks.arxiv = res.meta.stacks.arxiv;
    }
    // Prefer a published DOI over none or arXiv's.
    if let Some(doi) = res.meta.doi {
        if meta
            .doi
            .as_deref()
            .is_none_or(|d| ident::arxiv_from_doi(d).is_some())
        {
            meta.doi = Some(doi);
        }
    }
    let status = match original {
        None => {
            notes.push(format!("duplicate of existing item {key}"));
            AddStatus::Exists
        }
        Some(o)
            if meta
                .stacks
                .files
                .iter()
                .any(|f| f.sha256 == sha256(&o.bytes)) =>
        {
            notes.push(format!("identical file already stored in {key}"));
            AddStatus::Exists
        }
        Some(o) => {
            let primary = meta.primary().is_none();
            let path = store_file(lib, &mut meta, o, None, primary)?;
            notes.push(format!(
                "matched existing item {key}; stored the file as {path}"
            ));
            AddStatus::Merged
        }
    };
    lib.save(&meta)?;
    Ok(AddResult::new(&meta, status, notes))
}

/// Write a file into an item and record it in `meta` (the caller saves). A new primary
/// demotes the old one to `versions/` and queues reconversion unless a structured source
/// (arXiv HTML) takes precedence. Returns the item-relative path.
fn store_file(
    lib: &Library,
    meta: &mut Meta,
    o: Original,
    label: Option<String>,
    primary: bool,
) -> Result<String> {
    let dir = lib.dir(&meta.key);
    let sha = sha256(&o.bytes);
    let label = label.or(o.label);
    let path = if primary {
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
            old.path = moved;
            old.role = Role::Version;
        }
        format!("original.{}", o.ext)
    } else {
        let name = label
            .clone()
            .unwrap_or_else(|| format!("version-{}", short(&sha)));
        free_path(&dir, &name, o.ext)
    };
    atomic_write(&dir.join(&path), &o.bytes)?;
    meta.stacks.files.push(FileEntry {
        path: path.clone(),
        role: if primary {
            Role::Primary
        } else {
            Role::Version
        },
        sha256: sha,
        label,
        source: o.source,
    });
    if primary && !meta.has_source() {
        meta.stacks.conversion.status = Status::Pending;
    }
    Ok(path)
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
    let o = if Path::new(what).is_file() {
        local_original(lib, Path::new(what), &mut notes)?
    } else if is_http(what) {
        let r = Http::new(&lib.config)?.get(what, "*/*")?;
        if is_pdf(&r.body) {
            Original {
                bytes: r.body,
                ext: "pdf",
                source: Some(r.url),
                label: None,
            }
        } else if looks_html(&r.body) || r.content_type.contains("html") {
            let mut o = fetched_html(lib, r.body, &r.url, &mut notes);
            o.label = Some(format!("snapshot-{}", chrono::Utc::now().format("%Y%m%d")));
            o
        } else {
            return Err(err!(InvalidInput, "{what}: not a PDF or HTML document"));
        }
    } else {
        return Err(err!(
            NotFound,
            "'{what}' is neither an existing file nor a URL"
        ));
    };
    attach_original(lib, key, o, label, primary, notes)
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
    let meta = lib.load(key)?;
    if !is_pdf(&bytes) {
        return Err(err!(InvalidInput, "the file sent for {key} is not a PDF"));
    }
    if check_title {
        let tmp = lib.state("tmp").join(format!(
            "check-{}-{}.pdf",
            std::process::id(),
            short(&sha256(&bytes))
        ));
        atomic_write(&tmp, &bytes)?;
        let shows_title = remote::pdf_has_title(&tmp, &meta.title);
        let _ = std::fs::remove_file(&tmp);
        if shows_title == Some(false) {
            return Err(err!(
                Conflict,
                "this PDF does not look like '{}': its first pages do not show that title",
                meta.title
            ));
        }
    }
    let o = Original {
        bytes,
        ext: "pdf",
        source,
        label: None,
    };
    attach_original(lib, key, o, None, false, Vec::new())
}

fn attach_original(
    lib: &Library,
    key: &str,
    o: Original,
    label: Option<String>,
    primary: bool,
    notes: Vec<String>,
) -> Result<AttachResult> {
    // Load only now: a download may have taken a while and the worker may have written.
    let mut meta = lib.load(key)?;
    let result = |meta: &Meta, path: String, role, unchanged, notes| AttachResult {
        key: key.into(),
        path,
        role,
        unchanged,
        conversion: meta.stacks.conversion.clone(),
        notes,
    };
    if let Some(f) = meta
        .stacks
        .files
        .iter()
        .find(|f| f.sha256 == sha256(&o.bytes))
    {
        return Ok(result(&meta, f.path.clone(), f.role, true, notes));
    }
    let primary = primary || meta.primary().is_none();
    let path = store_file(lib, &mut meta, o, label, primary)?;
    lib.save(&meta)?;
    let role = if primary {
        Role::Primary
    } else {
        Role::Version
    };
    Ok(result(&meta, path, role, false, notes))
}
