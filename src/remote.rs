//! Metadata from the network: DOI content negotiation / Crossref, arXiv, Semantic Scholar,
//! Unpaywall; and identifying local PDFs (identifier sniffing, Crossref search).

use crate::config::Config;
use crate::error::{Code, Result};
use crate::ident;
use crate::meta::{Date, Meta, Name};
use crate::util::collapse_ws;
use serde_json::Value as Json;
use std::io::Read as _;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs as _};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

const USER_AGENT: &str = concat!(
    "stacks/",
    env!("CARGO_PKG_VERSION"),
    " (local literature manager)"
);

/// Largest response kept. A link found in a page can serve anything for as long as the
/// timeout allows.
const MAX_BODY: u64 = 256 << 20;

pub struct Http {
    /// For addresses the user gave.
    client: reqwest::blocking::Client,
    /// For addresses found in a page or an API reply: never reaches the local network.
    public: reqwest::blocking::Client,
    enabled: bool,
    unpaywall_email: Option<String>,
}

pub struct Response {
    /// Final URL after redirects.
    pub url: String,
    pub content_type: String,
    pub body: Vec<u8>,
}

/// Whether `host` (from a URL) is this computer or a device on the local network: by address,
/// or by a name that only resolves locally. Public names that resolve to such an address are
/// caught by `PublicOnly`.
fn local_host(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    let h = h.trim_end_matches('.').to_ascii_lowercase();
    if let Ok(ip) = h.parse::<IpAddr>() {
        return local_ip(ip);
    }
    const LOCAL: [&str; 6] = [
        ".localhost",
        ".local",
        ".internal",
        ".lan",
        ".home",
        ".home.arpa",
    ];
    !h.contains('.') || LOCAL.iter().any(|s| h.ends_with(s))
}

/// Loopback, private, link-local, carrier-NAT (also Tailscale), multicast and unspecified.
fn local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, ..] = v.octets();
            a == 0
                || v.is_loopback()
                || v.is_private()
                || v.is_link_local()
                || v.is_multicast()
                || v.is_broadcast()
                || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return local_ip(IpAddr::V4(v4));
            }
            let first = v.segments()[0];
            v.is_unspecified()
                || v.is_loopback()
                || v.is_multicast()
                || first & 0xfe00 == 0xfc00
                || first & 0xffc0 == 0xfe80
        }
    }
}

/// Name lookup for the `public` client: addresses on the local network are left out, so a
/// public name pointed at 127.0.0.1 or a router gets no connection.
struct PublicOnly;

impl PublicOnly {
    fn lookup(name: &str) -> std::result::Result<reqwest::dns::Addrs, BoxError> {
        let all = (name, 0).to_socket_addrs()?;
        let public: Vec<SocketAddr> = all.filter(|a| !local_ip(a.ip())).collect();
        if public.is_empty() {
            return Err(format!("{name} is an address on the local network").into());
        }
        Ok(Box::new(public.into_iter()))
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move { PublicOnly::lookup(name.as_str()) })
    }
}

/// Follow redirects, except into the local network: never for the `public` client (`strict`),
/// and otherwise only when the address the user gave was local itself.
fn redirects(strict: bool) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        let local = |u: &reqwest::Url| u.host_str().is_none_or(local_host);
        let from_local = attempt.previous().first().is_some_and(local);
        if attempt.previous().len() > 10 {
            attempt.error("too many redirects")
        } else if local(attempt.url()) && (strict || !from_local) {
            attempt.error("redirected to an address on the local network")
        } else {
            attempt.follow()
        }
    })
}

impl Http {
    pub fn new(cfg: &Config) -> Result<Http> {
        let builder = |strict: bool| {
            // The blocking client applies this to each wait (for the reply, for each read of
            // the body), not to the whole download, so large files on slow links still arrive.
            reqwest::blocking::Client::builder()
                .user_agent(USER_AGENT)
                .timeout(Duration::from_secs(cfg.network.timeout_secs))
                .connect_timeout(Duration::from_secs(20))
                .redirect(redirects(strict))
        };
        Ok(Http {
            client: builder(false).build()?,
            public: builder(true).dns_resolver(Arc::new(PublicOnly)).build()?,
            enabled: cfg.network.enabled,
            unpaywall_email: cfg
                .network
                .unpaywall_email
                .clone()
                .filter(|e| !e.is_empty()),
        })
    }

    /// GET an address the user gave, with an Accept header. 404 → `not_found`, other failures
    /// → `network`. Rate limits (429/503, e.g. arXiv's API under load) are retried twice,
    /// honouring a short Retry-After.
    pub fn get(&self, url: &str, accept: &str) -> Result<Response> {
        self.fetch(&self.client, url, accept)
    }

    /// GET an address found in a page or an API reply (a PDF link, an image). Whoever wrote
    /// the page chose it, so it must not reach this computer or the local network, unless
    /// `page`, the address it was found on, is that same local host.
    pub fn get_found(&self, url: &str, accept: &str, page: Option<&str>) -> Result<Response> {
        let host = |u: &str| Some(reqwest::Url::parse(u).ok()?.host_str()?.to_lowercase());
        let target = host(url).ok_or_else(|| err!(Network, "GET {url}: not a web address"))?;
        if !local_host(&target) {
            return self.fetch(&self.public, url, accept);
        }
        if page.and_then(host).as_deref() == Some(&target) {
            return self.fetch(&self.client, url, accept);
        }
        Err(err!(
            Network,
            "GET {url}: refused, the link points into the local network"
        ))
    }

    fn fetch(
        &self,
        client: &reqwest::blocking::Client,
        url: &str,
        accept: &str,
    ) -> Result<Response> {
        if !self.enabled {
            return Err(err!(
                Network,
                "network access is disabled ([network] enabled = false)"
            ));
        }
        let mut attempt = 0;
        let resp = loop {
            let resp = client
                .get(url)
                .header(reqwest::header::ACCEPT, accept)
                .send()
                .map_err(|e| err!(Network, "GET {url}: {}", chain(&e)))?;
            let code = resp.status().as_u16();
            if !matches!(code, 429 | 503) || attempt == 2 {
                break resp;
            }
            attempt += 1;
            let retry_after = resp.headers().get(reqwest::header::RETRY_AFTER);
            let wait = retry_after.and_then(|v| v.to_str().ok()?.trim().parse().ok());
            std::thread::sleep(Duration::from_secs(wait.unwrap_or(3 * attempt).min(30)));
        };
        let status = resp.status();
        if status.as_u16() == 404 {
            return Err(err!(NotFound, "GET {url}: 404 not found"));
        }
        if !status.is_success() {
            return Err(err!(Network, "GET {url}: HTTP {status}"));
        }
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let url_final = resp.url().to_string();
        let mut body = Vec::new();
        resp.take(MAX_BODY + 1)
            .read_to_end(&mut body)
            .map_err(|e| err!(Network, "GET {url}: {e}"))?;
        if body.len() as u64 > MAX_BODY {
            return Err(err!(
                Network,
                "GET {url}: larger than {} MB",
                MAX_BODY >> 20
            ));
        }
        Ok(Response {
            url: url_final,
            content_type,
            body,
        })
    }

    pub fn json(&self, url: &str) -> Result<Json> {
        Ok(serde_json::from_slice(
            &self.get(url, "application/json")?.body,
        )?)
    }
}

/// An error with its causes, so "redirected to an address on the local network" is not hidden
/// behind reqwest's "error following redirect".
fn chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        out.push_str(&format!(": {s}"));
        source = s.source();
    }
    out
}

/// Metadata for a new item, plus where its files can be fetched.
#[derive(Debug, Default)]
pub struct Resolved {
    /// Item metadata, including `stacks.kind`, `stacks.arxiv` and `stacks.needs_review`.
    pub meta: Meta,
    pub arxiv_version: Option<String>,
    /// Candidate PDF URLs, best first: (url, label).
    pub pdf_urls: Vec<(String, String)>,
    /// How the metadata was found, for the user.
    pub notes: Vec<String>,
}

impl Resolved {
    fn add_pdf(&mut self, url: String, label: &str) {
        if !self.pdf_urls.iter().any(|(u, _)| *u == url) {
            self.pdf_urls.push((url, label.into()));
        }
    }
}

// ---------------- DOI ----------------

/// `base` with `doi` appended to its path and `query` added, escaped: DOIs may contain `#`, `?`
/// and the like.
fn doi_url(base: &str, doi: &str, query: &[(&str, &str)]) -> String {
    let mut u = reqwest::Url::parse(base).expect("valid base URL");
    u.path_segments_mut()
        .expect("base URL has a path")
        .pop_if_empty()
        .extend(doi.split('/'));
    if !query.is_empty() {
        u.query_pairs_mut().extend_pairs(query);
    }
    u.into()
}

/// CSL-JSON for a DOI: doi.org content negotiation, else the Crossref API.
fn csl_for_doi(http: &Http, doi: &str) -> Result<Json> {
    let csl = "application/vnd.citationstyles.csl+json";
    match http.get(&doi_url("https://doi.org/", doi, &[]), csl) {
        Ok(r) if r.content_type.contains("json") => return Ok(serde_json::from_slice(&r.body)?),
        Err(e) if e.code == Code::NotFound => return Err(err!(NotFound, "DOI {doi} not found")),
        _ => {}
    }
    let v = http.json(&doi_url("https://api.crossref.org/works/", doi, &[]))?;
    v.get("message")
        .cloned()
        .ok_or_else(|| err!(NotFound, "DOI {doi} not found"))
}

fn meta_for_doi(http: &Http, doi: &str) -> Result<Meta> {
    let mut m = Meta::default();
    m.apply_csl_json(&csl_for_doi(http, doi)?);
    m.doi = Some(doi.to_lowercase());
    Ok(m)
}

pub fn resolve_doi(http: &Http, doi: &str) -> Result<Resolved> {
    let mut r = Resolved {
        meta: meta_for_doi(http, doi)?,
        ..Resolved::default()
    };
    r.meta
        .url
        .get_or_insert_with(|| format!("https://doi.org/{doi}"));
    find_open_access(http, &mut r, doi);
    Ok(r)
}

/// Best-effort search for open-access PDFs and an arXiv twin of a DOI.
fn find_open_access(http: &Http, r: &mut Resolved, doi: &str) {
    let s2 = doi_url(
        "https://api.semanticscholar.org/graph/v1/paper/",
        &format!("DOI:{doi}"),
        &[("fields", "openAccessPdf,externalIds")],
    );
    if let Ok(v) = http.json(&s2) {
        if let Some(u) = v
            .pointer("/openAccessPdf/url")
            .and_then(Json::as_str)
            .filter(|u| !u.is_empty())
        {
            r.add_pdf(u.into(), "open-access");
        }
        if let Some(ax) = v.pointer("/externalIds/ArXiv").and_then(Json::as_str) {
            if r.meta.stacks.arxiv.is_none() {
                r.meta.stacks.arxiv = Some(ax.into());
                r.notes
                    .push(format!("arXiv version found via Semantic Scholar: {ax}"));
            }
        }
    }
    if let Some(email) = &http.unpaywall_email {
        let url = doi_url("https://api.unpaywall.org/v2/", doi, &[("email", email)]);
        if let Ok(v) = http.json(&url) {
            if let Some(u) = v
                .pointer("/best_oa_location/url_for_pdf")
                .and_then(Json::as_str)
            {
                r.add_pdf(u.into(), "open-access");
            }
        }
    }
    if let Some(ax) = r.meta.stacks.arxiv.clone() {
        r.add_pdf(format!("https://arxiv.org/pdf/{ax}"), "arxiv");
    }
}

/// Crossref bibliographic search. Candidates must have their title in `page_text`; among
/// those, prefer ones whose year and venue also appear there (original over reprint).
fn crossref_search(http: &Http, query: &str, page_text: &str) -> Result<Option<String>> {
    let q: Vec<&str> = query.split_whitespace().take(80).collect();
    let url = reqwest::Url::parse_with_params(
        "https://api.crossref.org/works",
        &[
            ("query.bibliographic", q.join(" ").as_str()),
            ("rows", "10"),
            ("select", "DOI,title,issued,container-title,type"),
        ],
    )
    .map_err(|e| err!(InvalidInput, "{e}"))?;
    let v = http.json(url.as_str())?;
    let items = v
        .pointer("/message/items")
        .and_then(Json::as_array)
        .cloned()
        .unwrap_or_default();
    let page_norm = ident::norm_title(page_text);
    let best = items
        .iter()
        .enumerate()
        .filter_map(|(rank, it)| {
            let first = |k: &str| it.get(k)?.as_array()?.first()?.as_str();
            let doi = it.get("DOI")?.as_str()?;
            if !title_in_text(first("title")?, page_text) {
                return None;
            }
            let mut score = -(rank as i64);
            if let Some(y) = it.pointer("/issued/date-parts/0/0").and_then(Json::as_i64) {
                score += 20 * page_text.contains(&y.to_string()) as i64;
            }
            if let Some(c) = first("container-title").map(ident::norm_title) {
                score += 20 * (!c.is_empty() && page_norm.contains(&c)) as i64;
            }
            score += 5 * (it.get("type").and_then(Json::as_str) == Some("journal-article")) as i64;
            Some((score, doi.to_lowercase()))
        })
        .max_by_key(|(score, _)| *score);
    Ok(best.map(|(_, doi)| doi))
}

// ---------------- arXiv ----------------

/// Metadata for an arXiv id. If arXiv knows a published DOI, venue details come from it, but
/// files are still fetched from arXiv.
pub fn resolve_arxiv(http: &Http, id: &str, version: Option<&str>) -> Result<Resolved> {
    let (mut r, latest) = arxiv_lookup(http, id)?;
    let id = r.meta.stacks.arxiv.clone().unwrap_or_else(|| id.into());
    r.arxiv_version = version.map(str::to_string).or(latest);
    if let Some(pdoi) = r.meta.doi.replace(ident::arxiv_doi(&id)) {
        match csl_for_doi(http, &pdoi) {
            Ok(csl) => {
                let abs = r.meta.abstract_.take();
                r.meta.apply_csl_json(&csl);
                r.meta.abstract_ = r.meta.abstract_.take().or(abs);
                r.meta.csl.remove("genre");
                r.notes.push(format!("published version: doi:{pdoi}"));
            }
            Err(e) => r.notes.push(format!(
                "published version: doi:{pdoi}, but its details could not be fetched ({})",
                e.message
            )),
        }
        r.meta.doi = Some(pdoi);
    }
    let v = r.arxiv_version.clone().unwrap_or_default();
    r.add_pdf(format!("https://arxiv.org/pdf/{id}{v}"), "arxiv");
    Ok(r)
}

/// arXiv API lookup; on failure (it is aggressively rate limited) read the abstract page's
/// citation_* tags instead. Returns metadata (published DOI in `meta.doi`) and latest version.
fn arxiv_lookup(http: &Http, id: &str) -> Result<(Resolved, Option<String>)> {
    let url = format!("https://export.arxiv.org/api/query?id_list={id}&max_results=1");
    match http.get(&url, "application/atom+xml") {
        Ok(resp) => parse_arxiv_atom(&String::from_utf8_lossy(&resp.body))
            .ok_or_else(|| err!(NotFound, "arXiv {id} not found")),
        Err(e) if e.code == Code::Network && http.enabled => {
            let fallback = || -> Result<(Resolved, Option<String>)> {
                let resp = http.get(&format!("https://arxiv.org/abs/{id}"), "text/html")?;
                let page =
                    crate::page::Page::parse(&String::from_utf8_lossy(&resp.body), &resp.url);
                let mut r = page.paper(&resp.url);
                if r.meta.title.is_empty() {
                    return Err(err!(
                        NotFound,
                        "arXiv {id}: no citation_title on the abstract page"
                    ));
                }
                r.meta.doi = r.meta.doi.filter(|d| ident::arxiv_from_doi(d).is_none());
                r.meta.stacks.arxiv = Some(page.arxiv().map_or(id.into(), |(i, _)| i));
                arxiv_defaults(&mut r.meta);
                Ok((r, None))
            };
            fallback().map_err(|e2| {
                err!(
                    Network,
                    "{}; abstract page fallback: {}",
                    e.message,
                    e2.message
                )
            })
        }
        Err(e) => Err(e),
    }
}

fn arxiv_defaults(m: &mut Meta) {
    let id = m.stacks.arxiv.clone().unwrap_or_default();
    m.csl_type = "article".into();
    m.container_title = Some("arXiv".into());
    m.url = Some(format!("https://arxiv.org/abs/{id}"));
    m.stacks.needs_review = false;
}

fn parse_arxiv_atom(xml: &str) -> Option<(Resolved, Option<String>)> {
    const ATOM: &str = "http://www.w3.org/2005/Atom";
    const ARXIV: &str = "http://arxiv.org/schemas/atom";
    let doc = roxmltree::Document::parse(xml).ok()?;
    let entry = doc
        .descendants()
        .find(|n| n.has_tag_name((ATOM, "entry")))?;
    let child = |ns: &str, name: &str| entry.children().find(|n| n.has_tag_name((ns, name)));
    let text = |ns, name| {
        child(ns, name)?
            .text()
            .map(collapse_ws)
            .filter(|t| !t.is_empty())
    };
    let title = text(ATOM, "title").filter(|t| t != "Error")?;
    let tail = text(ATOM, "id")?.rsplit("/abs/").next()?.to_string();
    let (id, version) = ident::parse_arxiv(&tail).unwrap_or((tail, None));

    let mut r = Resolved::default();
    let m = &mut r.meta;
    m.title = title;
    m.author = entry
        .children()
        .filter(|n| n.has_tag_name((ATOM, "author")))
        .filter_map(|a| {
            a.children()
                .find(|n| n.has_tag_name((ATOM, "name")))?
                .text()
        })
        .map(|n| Name::parse(&collapse_ws(n)))
        .collect();
    m.issued = text(ATOM, "published").as_deref().and_then(Date::parse);
    m.abstract_ = text(ATOM, "summary");
    m.doi = text(ARXIV, "doi").map(|d| d.to_lowercase());
    if let Some(c) = child(ARXIV, "primary_category").and_then(|n| n.attribute("term")) {
        m.csl.insert("genre".into(), format!("arXiv {c}").into());
    }
    m.stacks.arxiv = Some(id);
    arxiv_defaults(m);
    Some((r, version))
}

/// arXiv's LaTeXML HTML rendering, if it exists: (html, final URL for relative links).
pub fn fetch_arxiv_html(http: &Http, id: &str, version: Option<&str>) -> Option<(Vec<u8>, String)> {
    let url = format!("https://arxiv.org/html/{id}{}", version.unwrap_or(""));
    let r = http.get(&url, "text/html").ok()?;
    let head = String::from_utf8_lossy(&r.body[..r.body.len().min(200_000)]);
    let latexml = head.contains("ltx_document") || head.contains("ltx_page");
    (r.content_type.contains("html") && latexml).then_some((r.body, r.url))
}

// ---------------- local PDFs ----------------

struct PdfText {
    first_page: String,
    first_pages: String,
    title: Option<String>,
    author: Option<String>,
    year: Option<i64>,
}

/// Text of the first pages and the info dictionary, via poppler's pdftotext/pdfinfo.
fn pdf_text(path: &Path) -> Option<PdfText> {
    let pdftotext = |last: &str| -> Option<String> {
        let out = Command::new("pdftotext")
            .args(["-q", "-f", "1", "-l", last])
            .arg(path)
            .arg("-")
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let first_page = pdftotext("1")?;
    let first_pages = pdftotext("2").unwrap_or_else(|| first_page.clone());
    let mut t = PdfText {
        first_page,
        first_pages,
        title: None,
        author: None,
        year: None,
    };
    if let Ok(out) = Command::new("pdfinfo").arg(path).output() {
        let year = re!(r"(19|20)\d\d");
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let Some((k, v)) = line.split_once(':') else {
                continue;
            };
            let v = v.trim();
            match k {
                "Title" if !v.is_empty() => t.title = Some(v.into()),
                "Author" if !v.is_empty() => t.author = Some(v.into()),
                "CreationDate" => t.year = year.find(v).and_then(|m| m.as_str().parse().ok()),
                _ => {}
            }
        }
    }
    Some(t)
}

/// Does a candidate title plausibly appear in a PDF's first pages?
fn title_in_text(title: &str, text: &str) -> bool {
    let (title, text) = (ident::norm_title(title), ident::norm_title(text));
    if title.is_empty() || text.contains(&title) {
        return !title.is_empty();
    }
    let words: Vec<&str> = title.split(' ').filter(|w| w.len() > 2).collect();
    let text_words: std::collections::HashSet<&str> = text.split(' ').collect();
    let hits = words.iter().filter(|w| text_words.contains(*w)).count();
    words.len() >= 2 && hits as f64 / words.len() as f64 >= 0.85
}

/// Whether a PDF's first pages show `title`. None when that can't be told: poppler is missing,
/// or the PDF has little or no text (a scan).
pub fn pdf_has_title(path: &Path, title: &str) -> Option<bool> {
    let t = pdf_text(path)?;
    if t.first_pages.split_whitespace().count() < 50 {
        return None;
    }
    Some(title_in_text(title, &t.first_pages))
}

/// PDF info titles are often junk ("Microsoft Word - draft3.docx").
fn plausible_title(t: &str) -> bool {
    let l = t.to_lowercase();
    t.split_whitespace().count() >= 3
        && t.len() < 300
        && ![".pdf", ".dvi", ".doc", ".docx"]
            .iter()
            .any(|e| l.ends_with(e))
        && !l.starts_with("microsoft")
        && !l.contains("untitled")
}

/// Identify a PDF: an arXiv id or DOI printed in it, else a Crossref search on its first page,
/// else metadata guessed from it (`needs_review`). `name` (the file's name) is the title of
/// last resort.
pub fn resolve_pdf(http: &Http, path: &Path, name: &str) -> Resolved {
    let mut notes = Vec::new();
    let mut unconfirmed_arxiv = None;
    let text = pdf_text(path);
    let found = match &text {
        Some(t) => identify(http, t, &mut notes, &mut unconfirmed_arxiv),
        None => {
            notes.push(
                "pdftotext (poppler) not available; metadata guessed from the file name".into(),
            );
            None
        }
    };
    let mut r = found.unwrap_or_else(|| guess(text.as_ref(), name, unconfirmed_arxiv));
    notes.append(&mut r.notes);
    r.notes = notes;
    r
}

/// Metadata for a PDF from identifiers printed in it, or a Crossref search. An identifier only
/// counts when its title shows in the PDF, since cited papers' DOIs appear too. An arXiv id
/// that could not be looked up is left in `unconfirmed_arxiv`.
fn identify(
    http: &Http,
    t: &PdfText,
    notes: &mut Vec<String>,
    unconfirmed_arxiv: &mut Option<String>,
) -> Option<Resolved> {
    let shows = |title: &str| title_in_text(title, &t.first_pages);
    let (dois, arxiv) = ident::sniff(&t.first_pages);
    let mut arxiv_ids: Vec<String> = arxiv.into_iter().collect();
    for ax in dois.iter().filter_map(|d| ident::arxiv_from_doi(d)) {
        if !arxiv_ids.contains(&ax) {
            arxiv_ids.push(ax);
        }
    }
    for ax in arxiv_ids {
        match resolve_arxiv(http, &ax, None) {
            Ok(mut r) if shows(&r.meta.title) => {
                r.pdf_urls.clear();
                notes.push(format!("arXiv id found in PDF: {ax}"));
                return Some(r);
            }
            Ok(_) => notes.push(format!("arXiv id {ax} in PDF did not match its title")),
            Err(e) => {
                notes.push(format!(
                    "arXiv id {ax} found in PDF, but lookup failed: {}",
                    e.message
                ));
                unconfirmed_arxiv.get_or_insert(ax);
            }
        }
    }
    // A reference list can hold dozens of DOIs; the paper's own comes early if at all.
    let dois = dois.iter().filter(|d| ident::arxiv_from_doi(d).is_none());
    for d in dois.take(5) {
        match meta_for_doi(http, d) {
            Ok(meta) if shows(&meta.title) => {
                notes.push(format!("DOI found in PDF: {d}"));
                return Some(Resolved {
                    meta,
                    ..Resolved::default()
                });
            }
            Ok(_) => notes.push(format!(
                "DOI {d} in PDF did not match its title (probably a citation)"
            )),
            Err(_) => {}
        }
    }
    let head = t.first_page.split_whitespace().take(60);
    let head = head.collect::<Vec<_>>().join(" ");
    let query = match t.title.as_deref().filter(|t| plausible_title(t)) {
        Some(title) => format!("{title} {head}"),
        None => head,
    };
    let d = crossref_search(http, &query, &t.first_pages).ok()??;
    let meta = meta_for_doi(http, &d).ok()?;
    notes.push(format!("matched by Crossref title search: doi:{d}"));
    Some(Resolved {
        meta,
        ..Resolved::default()
    })
}

/// Metadata guessed from a PDF's info dictionary and first lines, else from `name`. An
/// unconfirmed arXiv id is kept so duplicates are still found and the metadata can be fixed.
fn guess(text: Option<&PdfText>, name: &str, arxiv: Option<String>) -> Resolved {
    let first_line = |t: &PdfText| {
        let line = t.first_page.lines().map(str::trim).find(|l| {
            l.split_whitespace().count() >= 3
                && l.len() < 200
                && !l.to_lowercase().contains("journal")
        });
        line.map(collapse_ws)
    };
    let mut r = Resolved::default();
    let m = &mut r.meta;
    m.title = text
        .and_then(|t| {
            t.title
                .clone()
                .filter(|x| plausible_title(x))
                .or_else(|| first_line(t))
        })
        .unwrap_or_else(|| name.replace(['_', '-'], " "));
    if let Some(a) = text.and_then(|t| t.author.as_deref()) {
        m.author = a
            .split([';', '&'])
            .flat_map(|s| s.split(" and "))
            .map(Name::parse)
            .filter(|n| n.family.as_deref().is_some_and(|f| !f.is_empty()))
            .collect();
    }
    m.issued = text.and_then(|t| t.year).map(|y| Date::new(vec![y]));
    let why = if arxiv.is_some() {
        "arXiv metadata unavailable"
    } else {
        "no identifier found"
    };
    m.stacks.arxiv = arxiv;
    m.stacks.needs_review = true;
    r.notes
        .push(format!("{why}; metadata guessed (needs_review = true)"));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_addresses() {
        for local in [
            "localhost",
            "127.0.0.1",
            "10.1.2.3",
            "192.168.0.1",
            "172.16.5.5",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "[::1]",
            "[fd00::1]",
            "[fe80::1]",
            "[::ffff:127.0.0.1]",
            "router",
            "nas.local",
            "x.internal",
            "Printer.LAN.",
        ] {
            assert!(local_host(local), "{local}");
        }
        for public in [
            "arxiv.org",
            "8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "[2606:4700::1]",
        ] {
            assert!(!local_host(public), "{public}");
        }
        // A name that resolves to this computer gets no address from the public lookup.
        assert!(PublicOnly::lookup("localhost").is_err());
    }

    /// A link found in a page may not reach the local network, unless the page is on that
    /// same host; an address the user gave may.
    #[test]
    fn found_links_stay_public() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        std::thread::spawn(move || {
            for req in server.incoming_requests() {
                let _ = match req.url() {
                    "/moved" => {
                        let to = tiny_http::Header::from_bytes("Location", "/file").unwrap();
                        req.respond(tiny_http::Response::empty(302).with_header(to))
                    }
                    _ => req.respond(tiny_http::Response::from_string("hello")),
                };
            }
        });
        let http = Http::new(&Config::default()).unwrap();
        let file = format!("{base}/file");
        assert_eq!(
            http.get(&format!("{base}/moved"), "*/*").unwrap().body,
            b"hello"
        );
        for page in [
            None,
            Some("https://evil.example/paper"),
            Some("http://localhost/x"),
        ] {
            let e = http.get_found(&file, "*/*", page).err().expect("refused");
            assert!(e.message.contains("local network"), "{}", e.message);
        }
        let own = format!("{base}/paper.html");
        assert_eq!(
            http.get_found(&file, "*/*", Some(&own)).unwrap().body,
            b"hello"
        );
        assert!(http.get_found("file:///etc/passwd", "*/*", None).is_err());
    }

    #[test]
    fn atom() {
        let xml = r#"<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom" xmlns:arxiv="http://arxiv.org/schemas/atom">
<entry><id>http://arxiv.org/abs/1706.03762v7</id><published>2017-06-12T17:57:34Z</published>
<title>Attention Is All
 You Need</title><summary> The dominant ... </summary>
<author><name>Ashish Vaswani</name></author><author><name>Noam Shazeer</name></author>
<arxiv:primary_category term="cs.CL"/></entry></feed>"#;
        let (r, version) = parse_arxiv_atom(xml).unwrap();
        assert_eq!(r.meta.stacks.arxiv.as_deref(), Some("1706.03762"));
        assert_eq!(version.as_deref(), Some("v7"));
        assert_eq!(r.meta.title, "Attention Is All You Need");
        assert_eq!(r.meta.author.len(), 2);
        assert_eq!(r.meta.year(), Some(2017));
        assert_eq!(r.meta.csl_str("genre").as_deref(), Some("arXiv cs.CL"));
    }

    #[test]
    fn doi_urls_are_escaped() {
        assert_eq!(
            doi_url("https://doi.org/", "10.1002/(sici)1;2-#", &[]),
            "https://doi.org/10.1002/(sici)1;2-%23"
        );
        assert_eq!(
            doi_url(
                "https://api.unpaywall.org/v2/",
                "10.1/a?b",
                &[("email", "a+b@c.org")]
            ),
            "https://api.unpaywall.org/v2/10.1/a%3Fb?email=a%2Bb%40c.org"
        );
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
