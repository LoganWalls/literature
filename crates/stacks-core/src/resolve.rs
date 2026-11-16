//! Metadata resolvers: DOI (content negotiation / Crossref), arXiv API, Semantic Scholar,
//! Unpaywall, HTML citation meta tags, and identifier sniffing in local PDFs.

use crate::config::Config;
use crate::error::{Error, Result};
use crate::ident;
use crate::meta::{collapse_ws, CslDate, Meta, Name};
use serde_json::Value as Json;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

pub struct Http {
    client: reqwest::blocking::Client,
    pub enabled: bool,
}

impl Http {
    pub fn new(cfg: &Config) -> Result<Http> {
        let client = reqwest::blocking::Client::builder()
            .user_agent(cfg.network.user_agent.clone())
            .timeout(Duration::from_secs(cfg.network.timeout_secs))
            .connect_timeout(Duration::from_secs(20))
            .build()?;
        Ok(Http {
            client,
            enabled: cfg.network.enabled,
        })
    }

    fn check(&self) -> Result<()> {
        if self.enabled {
            Ok(())
        } else {
            Err(Error::network(
                "network access disabled in stacks.toml ([network] enabled = false)",
            ))
        }
    }

    pub fn get(&self, url: &str, accept: Option<&str>) -> Result<reqwest::blocking::Response> {
        self.check()?;
        let mut rb = self.client.get(url);
        if let Some(a) = accept {
            rb = rb.header(reqwest::header::ACCEPT, a);
        }
        let resp = rb
            .send()
            .map_err(|e| Error::network(format!("GET {url}: {e}")))?;
        Ok(resp)
    }

    /// GET returning (final_url, content-type, body). Errors on non-2xx.
    pub fn fetch(&self, url: &str, accept: Option<&str>) -> Result<(String, String, Vec<u8>)> {
        // Rate limits (arXiv's API returns 429 under load) are retried with backoff,
        // honouring a short Retry-After.
        let mut attempt = 0;
        let resp = loop {
            let resp = self.get(url, accept)?;
            let code = resp.status().as_u16();
            if !(code == 429 || code == 503) || attempt >= 2 {
                break resp;
            }
            attempt += 1;
            let wait = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(3 * attempt)
                .min(30);
            std::thread::sleep(Duration::from_secs(wait));
        };
        let status = resp.status();
        let final_url = resp.url().to_string();
        let ctype = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if status.as_u16() == 404 {
            return Err(Error::not_found(format!("GET {url}: 404 not found")));
        }
        if !status.is_success() {
            return Err(Error::network(format!("GET {url}: HTTP {status}")));
        }
        let body = resp
            .bytes()
            .map_err(|e| Error::network(format!("GET {url}: {e}")))?
            .to_vec();
        Ok((final_url, ctype, body))
    }

    pub fn json(&self, url: &str) -> Result<Json> {
        let (_, _, body) = self.fetch(url, Some("application/json"))?;
        Ok(serde_json::from_slice(&body)?)
    }
}

/// Result of resolving an input to metadata + places to fetch files from.
#[derive(Debug, Default)]
pub struct Resolved {
    pub meta: Meta,
    pub doi: Option<String>,
    pub arxiv: Option<String>,
    pub arxiv_version: Option<String>,
    /// Candidate PDF URLs, best first: (url, label).
    pub pdf_urls: Vec<(String, String)>,
    pub needs_review: bool,
    /// Paper unless resolved as a web page / social post.
    pub kind: crate::meta::Kind,
    /// Notes on how metadata was obtained (for the user/agent).
    pub notes: Vec<String>,
}

impl Resolved {
    pub fn add_pdf(&mut self, url: String, label: &str) {
        if !self.pdf_urls.iter().any(|(u, _)| *u == url) {
            self.pdf_urls.push((url, label.to_string()));
        }
    }
}

// ---------------- DOI ----------------

pub fn csl_for_doi(http: &Http, doi: &str) -> Result<Json> {
    let url = format!("https://doi.org/{doi}");
    match http.fetch(&url, Some("application/vnd.citationstyles.csl+json")) {
        Ok((_, ctype, body)) if ctype.contains("json") => {
            return Ok(serde_json::from_slice(&body)?)
        }
        Ok(_) => {}
        Err(e) if e.code == crate::error::Code::NotFound => {
            return Err(Error::not_found(format!("DOI {doi} not found")));
        }
        Err(_) => {}
    }
    // Fallback: Crossref REST API (shape is close enough to CSL-JSON).
    let v = http.json(&format!("https://api.crossref.org/works/{doi}"))?;
    v.get("message")
        .cloned()
        .ok_or_else(|| Error::not_found(format!("DOI {doi} not found")))
}

pub fn resolve_doi(http: &Http, cfg: &Config, doi: &str) -> Result<Resolved> {
    let csl = csl_for_doi(http, doi)?;
    let mut r = Resolved::default();
    r.meta.apply_csl_json(&csl);
    r.meta.doi = Some(doi.to_lowercase());
    r.doi = Some(doi.to_lowercase());
    if r.meta.url.is_none() {
        r.meta.url = Some(format!("https://doi.org/{doi}"));
    }
    find_open_access(http, cfg, &mut r);
    Ok(r)
}

/// Look for open-access PDFs (and an arXiv twin) for a DOI. Best effort; failures are ignored.
pub fn find_open_access(http: &Http, cfg: &Config, r: &mut Resolved) {
    let Some(doi) = r.doi.clone() else { return };
    if cfg.network.semantic_scholar {
        let url = format!(
            "https://api.semanticscholar.org/graph/v1/paper/DOI:{doi}?fields=openAccessPdf,externalIds"
        );
        if let Ok(v) = http.json(&url) {
            if let Some(u) = v
                .pointer("/openAccessPdf/url")
                .and_then(|u| u.as_str())
                .filter(|u| !u.is_empty())
            {
                r.add_pdf(u.to_string(), "open-access");
            }
            if let Some(ax) = v.pointer("/externalIds/ArXiv").and_then(|u| u.as_str()) {
                if r.arxiv.is_none() {
                    r.arxiv = Some(ax.to_string());
                    r.notes
                        .push(format!("arXiv version found via Semantic Scholar: {ax}"));
                }
            }
        }
    }
    if let Some(email) = cfg
        .network
        .unpaywall_email
        .as_deref()
        .filter(|e| !e.is_empty())
    {
        let url = format!("https://api.unpaywall.org/v2/{doi}?email={email}");
        if let Ok(v) = http.json(&url) {
            if let Some(u) = v
                .pointer("/best_oa_location/url_for_pdf")
                .and_then(|u| u.as_str())
            {
                r.add_pdf(u.to_string(), "open-access");
            }
        }
    }
    if let Some(ax) = r.arxiv.clone() {
        r.add_pdf(format!("https://arxiv.org/pdf/{ax}"), "arxiv");
    }
}

/// Crossref bibliographic search. Candidates must have their title in `page_text`; among
/// those, prefer ones whose year and venue also appear there (original vs. reprint).
pub fn crossref_search(http: &Http, query: &str, page_text: &str) -> Result<Option<String>> {
    let q: String = query
        .split_whitespace()
        .take(80)
        .collect::<Vec<_>>()
        .join(" ");
    let url = reqwest::Url::parse_with_params(
        "https://api.crossref.org/works",
        &[
            ("query.bibliographic", q.as_str()),
            ("rows", "10"),
            ("select", "DOI,title,issued,container-title,type"),
        ],
    )
    .map_err(|e| Error::invalid(e.to_string()))?;
    let v = http.json(url.as_str())?;
    let items = v
        .pointer("/message/items")
        .and_then(|i| i.as_array())
        .cloned()
        .unwrap_or_default();
    let page_norm = ident::norm_title(page_text);
    let mut best: Option<(i32, String)> = None;
    for (rank, it) in items.iter().enumerate() {
        let first = |k: &str| {
            it.get(k)
                .and_then(|t| t.as_array())
                .and_then(|a| a.first())
                .and_then(|t| t.as_str())
        };
        let (Some(t), Some(d)) = (first("title"), it.get("DOI").and_then(|d| d.as_str())) else {
            continue;
        };
        if !title_in_text(t, page_text) {
            continue;
        }
        let mut score = -(rank as i32);
        if let Some(y) = it
            .pointer("/issued/date-parts/0/0")
            .and_then(|y| y.as_i64())
        {
            if page_text.contains(&y.to_string()) {
                score += 20;
            }
        }
        if let Some(c) = first("container-title") {
            let c = ident::norm_title(c);
            if !c.is_empty() && page_norm.contains(&c) {
                score += 20;
            }
        }
        if it.get("type").and_then(|t| t.as_str()) == Some("journal-article") {
            score += 5;
        }
        if best.as_ref().is_none_or(|(b, _)| score > *b) {
            best = Some((score, d.to_lowercase()));
        }
    }
    Ok(best.map(|(_, d)| d))
}

// ---------------- arXiv ----------------

pub struct ArxivEntry {
    pub id: String,
    pub version: Option<String>,
    pub title: String,
    pub summary: String,
    pub authors: Vec<String>,
    pub published: Option<String>,
    pub doi: Option<String>,
    pub journal_ref: Option<String>,
    pub category: Option<String>,
}

pub fn arxiv_lookup(http: &Http, id: &str) -> Result<ArxivEntry> {
    let url = format!("https://export.arxiv.org/api/query?id_list={id}&max_results=1");
    match http.fetch(&url, Some("application/atom+xml")) {
        Ok((_, _, body)) => {
            let text = String::from_utf8_lossy(&body);
            parse_arxiv_atom(&text).ok_or_else(|| Error::not_found(format!("arXiv {id} not found")))
        }
        // The export API is aggressively rate limited; the abstract page carries the same
        // core metadata as citation_* tags.
        Err(e) if e.code == crate::error::Code::Network && http.enabled => {
            arxiv_abs_lookup(http, id).map_err(|e2| {
                Error::network(format!(
                    "{}; abstract page fallback: {}",
                    e.message, e2.message
                ))
            })
        }
        Err(e) => Err(e),
    }
}

fn arxiv_abs_lookup(http: &Http, id: &str) -> Result<ArxivEntry> {
    let url = format!("https://arxiv.org/abs/{id}");
    let (final_url, _, body) = http.fetch(&url, Some("text/html"))?;
    let pm = parse_page_meta(&String::from_utf8_lossy(&body), &final_url);
    let title = pm.title.ok_or_else(|| {
        Error::not_found(format!("arXiv {id}: no citation_title on abstract page"))
    })?;
    Ok(ArxivEntry {
        id: pm.arxiv.unwrap_or_else(|| id.to_string()),
        version: None,
        title,
        summary: pm.abstract_.unwrap_or_default(),
        authors: pm.authors,
        published: pm.date.map(|d| d.replace('/', "-")),
        doi: pm.doi.filter(|d| !d.starts_with("10.48550/")),
        journal_ref: None,
        category: None,
    })
}

pub fn parse_arxiv_atom(xml: &str) -> Option<ArxivEntry> {
    const ATOM: &str = "http://www.w3.org/2005/Atom";
    const AX: &str = "http://arxiv.org/schemas/atom";
    let doc = roxmltree::Document::parse(xml).ok()?;
    let entry = doc
        .descendants()
        .find(|n| n.has_tag_name((ATOM, "entry")))?;
    let child_text = |ns: &str, name: &str| -> Option<String> {
        entry
            .children()
            .find(|n| n.has_tag_name((ns, name)))
            .and_then(|n| n.text())
            .map(collapse_ws)
            .filter(|t| !t.is_empty())
    };
    let idurl = child_text(ATOM, "id")?;
    let title = child_text(ATOM, "title")?;
    if title == "Error" {
        return None;
    }
    let tail = idurl.rsplit("/abs/").next()?.to_string();
    let (id, version) = match ident::parse_arxiv(&tail) {
        Some((i, v)) => (i, v),
        None => (tail, None),
    };
    let authors = entry
        .children()
        .filter(|n| n.has_tag_name((ATOM, "author")))
        .filter_map(|a| {
            a.children()
                .find(|n| n.has_tag_name((ATOM, "name")))
                .and_then(|n| n.text())
        })
        .map(collapse_ws)
        .collect();
    let category = entry
        .children()
        .find(|n| n.has_tag_name((AX, "primary_category")))
        .and_then(|n| n.attribute("term"))
        .map(str::to_string);
    Some(ArxivEntry {
        id,
        version,
        title,
        summary: child_text(ATOM, "summary").unwrap_or_default(),
        authors,
        published: child_text(ATOM, "published"),
        doi: child_text(AX, "doi").map(|d| d.to_lowercase()),
        journal_ref: child_text(AX, "journal_ref"),
        category,
    })
}

pub fn resolve_arxiv(
    http: &Http,
    cfg: &Config,
    id: &str,
    version: Option<&str>,
) -> Result<Resolved> {
    let e = arxiv_lookup(http, id)?;
    let mut r = Resolved::default();
    let m = &mut r.meta;
    m.csl_type = "article".into();
    m.title = e.title.clone();
    m.author = e.authors.iter().map(|a| Name::parse(a)).collect();
    m.issued = e.published.as_deref().and_then(CslDate::parse);
    m.container_title = Some("arXiv".into());
    m.number = Some(format!("arXiv:{}", e.id));
    m.doi = Some(format!("10.48550/arxiv.{}", e.id));
    m.url = Some(format!("https://arxiv.org/abs/{}", e.id));
    m.abstract_ = (!e.summary.is_empty()).then(|| e.summary.clone());
    if let Some(c) = &e.category {
        m.extra
            .insert("genre".into(), toml::Value::String(format!("arXiv {c}")));
    }
    r.arxiv = Some(e.id.clone());
    r.arxiv_version = version.map(str::to_string).or(e.version.clone());
    // Published version: take its metadata (venue, pages) but keep arXiv as the file source.
    if let Some(pdoi) = &e.doi {
        if let Ok(csl) = csl_for_doi(http, pdoi) {
            let abs = r.meta.abstract_.clone();
            r.meta.apply_csl_json(&csl);
            if r.meta.abstract_.is_none() {
                r.meta.abstract_ = abs;
            }
            r.meta.doi = Some(pdoi.clone());
            r.doi = Some(pdoi.clone());
            r.notes.push(format!("published version: doi:{pdoi}"));
        }
    }
    let v = r.arxiv_version.clone().unwrap_or_default();
    r.add_pdf(format!("https://arxiv.org/pdf/{}{}", e.id, v), "arxiv");
    let _ = cfg;
    Ok(r)
}

/// Fetch arXiv's LaTeXML HTML rendering. Returns (html, base_url) or None if unavailable.
pub fn fetch_arxiv_html(http: &Http, id: &str, version: Option<&str>) -> Option<(Vec<u8>, String)> {
    let v = version.unwrap_or("");
    let url = format!("https://arxiv.org/html/{id}{v}");
    let (final_url, ctype, body) = http.fetch(&url, Some("text/html")).ok()?;
    if !ctype.contains("html") {
        return None;
    }
    let head = String::from_utf8_lossy(&body[..body.len().min(200_000)]);
    if !head.contains("ltx_document") && !head.contains("ltx_page") {
        return None;
    }
    // Relative links (e.g. "2610.29162v1/fig.svg") resolve against the page URL itself.
    Some((body, final_url))
}

// ---------------- HTML pages ----------------

#[derive(Debug, Default)]
pub struct PageMeta {
    pub doi: Option<String>,
    pub arxiv: Option<String>,
    pub title: Option<String>,
    pub authors: Vec<String>,
    pub date: Option<String>,
    pub container: Option<String>,
    pub pdf_url: Option<String>,
    pub abstract_: Option<String>,
}

pub fn parse_page_meta(html: &str, base: &str) -> PageMeta {
    let doc = scraper::Html::parse_document(html);
    let sel = scraper::Selector::parse("meta").unwrap();
    let mut pm = PageMeta::default();
    for el in doc.select(&sel) {
        let v = el.value();
        let name = v
            .attr("name")
            .or(v.attr("property"))
            .unwrap_or("")
            .to_lowercase();
        let Some(content) = v.attr("content").map(str::trim).filter(|c| !c.is_empty()) else {
            continue;
        };
        match name.as_str() {
            "citation_doi" | "dc.identifier" | "prism.doi" | "bepress_citation_doi" => {
                if pm.doi.is_none() {
                    pm.doi = ident::normalize_doi(content.trim_start_matches("doi:"));
                }
            }
            "citation_arxiv_id" => pm.arxiv = Some(content.to_string()),
            "citation_title" | "dc.title" => {
                pm.title.get_or_insert_with(|| collapse_ws(content));
            }
            "og:title" => {
                if pm.title.is_none() {
                    pm.title = Some(collapse_ws(content));
                }
            }
            "citation_author" | "dc.creator" => pm.authors.push(collapse_ws(content)),
            "citation_publication_date" | "citation_date" | "citation_online_date" | "dc.date" => {
                pm.date.get_or_insert_with(|| content.replace('/', "-"));
            }
            "citation_journal_title" | "citation_conference_title" | "citation_inbook_title" => {
                pm.container.get_or_insert_with(|| content.to_string());
            }
            "citation_pdf_url" => {
                if let Ok(u) = reqwest::Url::parse(base).and_then(|b| b.join(content)) {
                    pm.pdf_url.get_or_insert_with(|| u.to_string());
                }
            }
            "citation_abstract" | "dc.description" => {
                pm.abstract_.get_or_insert_with(|| collapse_ws(content));
            }
            _ => {}
        }
    }
    pm
}

// ---------------- local PDFs ----------------

pub struct PdfText {
    pub first_page: String,
    pub first_pages: String,
    pub info_title: Option<String>,
    pub info_author: Option<String>,
    pub info_year: Option<i64>,
}

pub fn pdf_text(cfg: &Config, path: &Path) -> Option<PdfText> {
    let run = |args: &[&str]| -> Option<String> {
        let out = Command::new(&cfg.tools.pdftotext)
            .args(args)
            .arg(path)
            .arg("-")
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).to_string())
    };
    let first_page = run(&["-q", "-f", "1", "-l", "1"])?;
    let first_pages = run(&["-q", "-f", "1", "-l", "2"]).unwrap_or_else(|| first_page.clone());
    let mut info_title = None;
    let mut info_author = None;
    let mut info_year = None;
    let year_re = regex::Regex::new(r"(19|20)\d\d").unwrap();
    if let Ok(out) = Command::new(&cfg.tools.pdfinfo).arg(path).output() {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some((k, v)) = line.split_once(':') {
                let v = v.trim();
                match k.trim() {
                    "Title" if !v.is_empty() => info_title = Some(v.to_string()),
                    "Author" if !v.is_empty() => info_author = Some(v.to_string()),
                    "CreationDate" => {
                        info_year = year_re.find(v).and_then(|m| m.as_str().parse().ok())
                    }
                    _ => {}
                }
            }
        }
    }
    Some(PdfText {
        first_page,
        first_pages,
        info_title,
        info_author,
        info_year,
    })
}

/// Does a candidate title plausibly appear in the PDF's first pages?
pub fn title_in_text(title: &str, text: &str) -> bool {
    let t = ident::norm_title(title);
    let body = ident::norm_title(text);
    if t.is_empty() {
        return false;
    }
    if body.contains(&t) {
        return true;
    }
    let words: Vec<&str> = t.split(' ').filter(|w| w.len() > 2).collect();
    if words.len() < 2 {
        return false;
    }
    let body_words: std::collections::HashSet<&str> = body.split(' ').collect();
    let hit = words.iter().filter(|w| body_words.contains(*w)).count();
    hit as f64 / words.len() as f64 >= 0.85
}

pub fn plausible_info_title(t: &str) -> bool {
    let l = t.to_lowercase();
    t.split_whitespace().count() >= 3
        && t.len() < 300
        && !l.ends_with(".pdf")
        && !l.ends_with(".dvi")
        && !l.ends_with(".doc")
        && !l.ends_with(".docx")
        && !l.starts_with("microsoft")
        && !l.contains("untitled")
}

/// Resolve metadata for a local PDF: sniff identifiers, verify against the text,
/// else search Crossref by the first page, else fall back to guessed metadata.
pub fn resolve_pdf(http: &Http, cfg: &Config, path: &Path) -> Result<Resolved> {
    let text = pdf_text(cfg, path);
    let mut notes = Vec::new();
    let mut unresolved_arxiv: Option<String> = None;
    if let Some(t) = &text {
        let (doi, _) = ident::sniff(&t.first_page);
        let (doi2, arxiv) = ident::sniff(&t.first_pages);
        if let Some(ax) = arxiv {
            match resolve_arxiv(http, cfg, &ax, None) {
                Ok(mut r) => {
                    if title_in_text(&r.meta.title, &t.first_pages) {
                        r.pdf_urls.clear();
                        r.notes.push(format!("arXiv id found in PDF: {ax}"));
                        return Ok(r);
                    }
                    notes.push(format!("arXiv id {ax} in PDF did not match its title"));
                }
                Err(e) => {
                    notes.push(format!(
                        "arXiv id {ax} found in PDF, but lookup failed: {e}"
                    ));
                    unresolved_arxiv = Some(ax);
                }
            }
        }
        for d in [doi, doi2].into_iter().flatten() {
            if let Some(ax) = ident::arxiv_from_doi(&d) {
                if let Ok(mut r) = resolve_arxiv(http, cfg, &ax, None) {
                    r.pdf_urls.clear();
                    return Ok(r);
                }
            }
            match csl_for_doi(http, &d) {
                Ok(csl) => {
                    let mut m = Meta::default();
                    m.apply_csl_json(&csl);
                    if title_in_text(&m.title, &t.first_pages) {
                        let mut r = Resolved {
                            meta: m,
                            doi: Some(d.clone()),
                            ..Default::default()
                        };
                        r.meta.doi = Some(d.clone());
                        r.notes.push(format!("DOI found in PDF: {d}"));
                        return Ok(r);
                    }
                    notes.push(format!(
                        "DOI {d} in PDF did not match its title (probably a citation)"
                    ));
                }
                Err(e) if e.code == crate::error::Code::Network && !http.enabled => break,
                Err(_) => {}
            }
        }
        // Bibliographic search on the first page's text.
        if http.enabled {
            let head: String = t
                .first_page
                .split_whitespace()
                .take(60)
                .collect::<Vec<_>>()
                .join(" ");
            let query = match t.info_title.as_deref().filter(|t| plausible_info_title(t)) {
                Some(it) => format!("{it} {head}"),
                None => head,
            };
            if let Ok(Some(d)) = crossref_search(http, &query, &t.first_pages) {
                if let Ok(csl) = csl_for_doi(http, &d) {
                    let mut r = Resolved {
                        doi: Some(d.clone()),
                        ..Default::default()
                    };
                    r.meta.apply_csl_json(&csl);
                    r.meta.doi = Some(d.clone());
                    r.notes.extend(notes);
                    r.notes
                        .push(format!("matched by Crossref title search: doi:{d}"));
                    return Ok(r);
                }
            }
        }
    } else {
        notes.push("pdftotext not available; metadata guessed from file name".into());
    }

    // Fallback: guessed metadata.
    let mut r = Resolved {
        needs_review: true,
        notes,
        // Keep an unconfirmed arXiv id so dedup works and the user can fix metadata later.
        arxiv: unresolved_arxiv,
        ..Default::default()
    };
    r.meta.csl_type = "article".into();
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let (title, author, year) = match &text {
        Some(t) => (
            t.info_title
                .clone()
                .filter(|x| plausible_info_title(x))
                .or_else(|| guess_title(&t.first_page)),
            t.info_author.clone(),
            t.info_year,
        ),
        None => (None, None, None),
    };
    r.meta.title = title.unwrap_or_else(|| stem.replace(['_', '-'], " "));
    if let Some(a) = author {
        r.meta.author = a
            .split([';', '&'])
            .flat_map(|s| s.split(" and "))
            .map(Name::parse)
            .filter(|n| n.family.is_some())
            .collect();
    }
    r.meta.issued = year.map(|y| CslDate::from_ymd(vec![y]));
    let why = if r.arxiv.is_some() {
        "arXiv metadata unavailable"
    } else {
        "no identifier found"
    };
    r.notes
        .push(format!("{why}; metadata guessed (needs_review = true)"));
    Ok(r)
}

fn guess_title(first_page: &str) -> Option<String> {
    first_page
        .lines()
        .map(str::trim)
        .find(|l| {
            l.split_whitespace().count() >= 3
                && l.len() < 200
                && !l.to_lowercase().contains("journal")
        })
        .map(collapse_ws)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atom() {
        let xml = r#"<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom" xmlns:arxiv="http://arxiv.org/schemas/atom">
<entry><id>http://arxiv.org/abs/1706.03762v7</id><published>2017-06-12T17:57:34Z</published>
<title>Attention Is All
 You Need</title><summary> The dominant ... </summary>
<author><name>Ashish Vaswani</name></author><author><name>Noam Shazeer</name></author>
<arxiv:primary_category term="cs.CL"/></entry></feed>"#;
        let e = parse_arxiv_atom(xml).unwrap();
        assert_eq!(e.id, "1706.03762");
        assert_eq!(e.version.as_deref(), Some("v7"));
        assert_eq!(e.title, "Attention Is All You Need");
        assert_eq!(e.authors.len(), 2);
    }

    #[test]
    fn page_meta() {
        let html = r#"<html><head><meta name="citation_title" content="A Paper"><meta name="citation_doi" content="10.1234/ABC">
<meta name="citation_author" content="Doe, Jane"><meta name="citation_pdf_url" content="/x.pdf"></head></html>"#;
        let pm = parse_page_meta(html, "https://ex.org/a/b");
        assert_eq!(pm.doi.as_deref(), Some("10.1234/abc"));
        assert_eq!(pm.pdf_url.as_deref(), Some("https://ex.org/x.pdf"));
    }

    #[test]
    fn title_match() {
        assert!(title_in_text(
            "Advances in Prospect Theory: Cumulative Representation",
            "ADVANCES IN PROSPECT\nTHEORY: CUMULATIVE REPRESENTATION OF"
        ));
        assert!(!title_in_text(
            "Something else entirely here",
            "Advances in prospect theory"
        ));
    }
}
