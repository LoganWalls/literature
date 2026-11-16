//! HTML pages: metadata (citation_* tags, JSON-LD, OpenGraph), classifying a page as a paper,
//! web page or social post, and single-file snapshots via `monolith`.

use crate::error::{Code, Result};
use crate::ident;
use crate::library::Library;
use crate::meta::{Date, Kind, Name};
use crate::remote::{self, Http, Resolved};
use crate::util::{collapse_ws, head, which};
use scraper::{Html, Selector};
use serde_json::Value as Json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

// Meta tag names, most specific first.
const CITATION_TITLE: &[&str] = &["citation_title", "dc.title"];
const CITATION_AUTHORS: &[&str] = &["citation_author", "dc.creator"];
const CITATION_DATE: &[&str] = &[
    "citation_publication_date",
    "citation_date",
    "citation_online_date",
    "dc.date",
];
const CITATION_VENUE: &[&str] = &[
    "citation_journal_title",
    "citation_conference_title",
    "citation_inbook_title",
];
const CITATION_ABSTRACT: &[&str] = &["citation_abstract", "dc.description"];
const DOI: &[&str] = &[
    "citation_doi",
    "dc.identifier",
    "prism.doi",
    "bepress_citation_doi",
];
const OG_TITLE: &[&str] = &["og:title", "twitter:title"];
const SITE: &[&str] = &["og:site_name", "application-name"];
const DESCRIPTION: &[&str] = &["og:description", "description", "twitter:description"];
const AUTHORS: &[&str] = &[
    "author",
    "article:author",
    "dc.creator",
    "parsely-author",
    "sailthru.author",
];
const DATE: &[&str] = &[
    "article:published_time",
    "datepublished",
    "date",
    "dc.date",
    "parsely-pub-date",
    "pubdate",
];

/// Everything stacks reads from a page's HTML.
#[derive(Debug, Default)]
pub struct Page {
    /// `<meta name|property|itemprop=... content=...>`, by lowercased name, in page order.
    meta: HashMap<String, Vec<String>>,
    base: String,
    html_title: Option<String>,
    canonical: Option<String>,
    lang: Option<String>,
    /// First `<time datetime>`, preferring one inside `<article>`.
    time: Option<String>,
    ld: LinkedData,
    /// The URL recorded in a page saved by SingleFile, monolith or a browser.
    saved_from: Option<String>,
}

/// The main schema.org entity in the page's JSON-LD.
#[derive(Debug, Default)]
struct LinkedData {
    kind: Option<String>,
    titles: Vec<String>,
    authors: Vec<String>,
    date: Option<String>,
    publisher: Option<String>,
    description: Option<String>,
}

impl Page {
    pub fn parse(html: &str, base: &str) -> Page {
        let doc = Html::parse_document(html);
        let sel = |s: &str| Selector::parse(s).unwrap();
        let first = |s: &str| doc.select(&sel(s)).next();
        let mut page = Page {
            base: base.into(),
            html_title: first("title").map(|t| collapse_ws(&t.text().collect::<String>())),
            canonical: first(r#"link[rel="canonical"]"#)
                .and_then(|l| l.value().attr("href"))
                .map(Into::into),
            lang: first("html")
                .and_then(|h| h.value().attr("lang"))
                .map(Into::into),
            time: first("article time[datetime]")
                .or_else(|| first("time[datetime]"))
                .and_then(|t| t.value().attr("datetime"))
                .map(Into::into),
            saved_from: saved_from_url(html),
            ..Page::default()
        };
        for el in doc.select(&sel("meta")) {
            let v = el.value();
            let name = v.attr("name").or(v.attr("property")).or(v.attr("itemprop"));
            if let (Some(name), Some(content)) = (name, v.attr("content").map(collapse_ws)) {
                if !content.is_empty() {
                    page.meta
                        .entry(name.to_lowercase())
                        .or_default()
                        .push(content);
                }
            }
        }
        for script in doc.select(&sel(r#"script[type="application/ld+json"]"#)) {
            if let Ok(v) = serde_json::from_str::<Json>(script.text().collect::<String>().trim()) {
                page.ld.collect(&v);
            }
        }
        page
    }

    /// The first value among meta tags `names` (in priority order).
    fn get(&self, names: &[&str]) -> Option<String> {
        names
            .iter()
            .find_map(|n| self.meta.get(*n)?.first().cloned())
    }

    fn all(&self, names: &[&str]) -> Vec<String> {
        names
            .iter()
            .flat_map(|n| self.meta.get(*n).into_iter().flatten().cloned())
            .collect()
    }

    pub fn doi(&self) -> Option<String> {
        self.all(DOI)
            .iter()
            .find_map(|d| ident::normalize_doi(d.trim_start_matches("doi:")))
    }

    pub fn arxiv(&self) -> Option<(String, Option<String>)> {
        ident::parse_arxiv(&self.get(&["citation_arxiv_id"])?)
    }

    fn pdf_url(&self) -> Option<String> {
        let u = reqwest::Url::parse(&self.base)
            .ok()?
            .join(&self.get(&["citation_pdf_url"])?)
            .ok()?;
        Some(u.into())
    }

    /// A scholarly page described by citation_* tags.
    pub fn paper(&self, url: &str) -> Resolved {
        let mut r = Resolved::default();
        let m = &mut r.meta;
        m.title = self.get(CITATION_TITLE).unwrap_or_default();
        m.author = self
            .all(CITATION_AUTHORS)
            .iter()
            .map(|a| Name::parse(a))
            .collect();
        m.issued = self
            .get(CITATION_DATE)
            .and_then(|d| Date::parse(&d.replace('/', "-")));
        m.container_title = self.get(CITATION_VENUE);
        m.csl_type = if m.container_title.is_some() {
            "article-journal"
        } else {
            "article"
        }
        .into();
        m.url = (!url.is_empty()).then(|| url.into());
        m.doi = self.doi();
        m.abstract_ = self.get(CITATION_ABSTRACT);
        m.stacks.needs_review = m.doi.is_none();
        r.notes
            .push("metadata from the page's citation_* tags".into());
        r
    }

    /// A web page or social post. `url` is where the page was fetched from (or the URL given
    /// with a saved file); it beats the canonical link and any "saved from" URL.
    pub fn web(&self, url: Option<&str>) -> Resolved {
        let canonical = self.canonical.clone().or_else(|| self.get(&["og:url"]));
        let page_url = url
            .map(str::to_string)
            .or_else(|| canonical.clone().filter(|c| c.starts_with("http")))
            .or_else(|| self.saved_from.clone());
        let ld_kind = self.ld.kind.as_deref().unwrap_or("");
        let is_post = [page_url.as_deref(), canonical.as_deref()]
            .into_iter()
            .flatten()
            .any(is_social)
            || matches!(ld_kind, "SocialMediaPosting" | "DiscussionForumPosting");

        // JSON-LD headlines are sometimes descriptions (Wikipedia): prefer one contained in
        // the page's own title.
        let page_title = self
            .get(OG_TITLE)
            .or(self.html_title.clone())
            .filter(|t| !t.is_empty());
        let ld_title = (self.ld.titles.iter())
            .find(|t| page_title.as_deref().unwrap_or("").contains(t.as_str()))
            .or(self.ld.titles.first());
        let mut title = ld_title.cloned().or(page_title);
        let mut authors = if self.ld.authors.is_empty() {
            let mut seen = std::collections::HashSet::new();
            let names = self.all(AUTHORS).into_iter();
            names
                .filter(|a| !a.starts_with("http") && seen.insert(a.clone()))
                .collect()
        } else {
            self.ld.authors.clone()
        };
        let description = self.get(DESCRIPTION).or(self.ld.description.clone());

        if is_post {
            // X: `Name on X: "post text" / X`.  Bluesky: `Name (@handle)`, text in the description.
            let x = re!(r#"^(.+?) on (?:X|Twitter): ["“](.*)["”]\s*(?:/ (?:X|Twitter))?$"#);
            let bsky = re!(r"^(.*?)\s*\((@[\w.\-]+)\)$");
            if let Some(c) = title.as_deref().and_then(|t| x.captures(t)) {
                if authors.is_empty() {
                    authors.push(c[1].into());
                }
                title = Some(c[2].into());
            } else if let Some(c) = title.as_deref().and_then(|t| bsky.captures(t)) {
                if authors.is_empty() {
                    authors.push(
                        if c[1].trim().is_empty() {
                            &c[2]
                        } else {
                            c[1].trim()
                        }
                        .into(),
                    );
                }
                title = description.clone().or(title);
            }
            title = title.map(|t| truncate_words(&t, 120));
        }

        let mut r = Resolved::default();
        let m = &mut r.meta;
        m.stacks.needs_review = title.is_none() || (is_post && authors.is_empty());
        m.title = title
            .or(page_url.clone())
            .unwrap_or_else(|| "Untitled page".into());
        m.author = authors
            .iter()
            .map(|a| {
                if looks_personal(a) {
                    Name::parse(a)
                } else {
                    Name::literal(a)
                }
            })
            .collect();
        m.issued = (self
            .ld
            .date
            .clone()
            .or(self.get(DATE))
            .or(self.time.clone()))
        .and_then(|d| Date::parse(&d))
        .or_else(|| page_url.as_deref().and_then(date_from_url));
        m.container_title = (self.get(SITE).or(self.ld.publisher.clone()))
            .or_else(|| page_url.as_deref().and_then(host));
        m.url = page_url;
        m.abstract_ = description; // for posts, usually the post text
        m.csl_type = match ld_kind {
            _ if is_post => "post",
            "BlogPosting" | "LiveBlogPosting" => "post-weblog",
            t if t.ends_with("NewsArticle") => "article-newspaper",
            _ => "webpage",
        }
        .into();
        if let Some(lang) = &self.lang {
            m.csl.insert("language".into(), lang.clone().into());
        }
        m.csl.insert(
            "accessed".into(),
            toml::Value::try_from(Date::today()).expect("date"),
        );
        m.stacks.kind = if is_post { Kind::Post } else { Kind::Web };
        r.notes.push(format!(
            "web {} (metadata from {})",
            if is_post { "post" } else { "page" },
            if self.ld.kind.is_some() {
                "JSON-LD/OpenGraph"
            } else {
                "OpenGraph/meta tags"
            }
        ));
        r
    }
}

const LD_ARTICLE_TYPES: &[&str] = &[
    "Article",
    "BlogPosting",
    "NewsArticle",
    "ScholarlyArticle",
    "TechArticle",
    "Report",
    "SocialMediaPosting",
    "DiscussionForumPosting",
    "Posting",
    "AnalysisNewsArticle",
    "OpinionNewsArticle",
    "ReportageNewsArticle",
    "LiveBlogPosting",
    "WebPage",
];

impl LinkedData {
    fn collect(&mut self, v: &Json) {
        match v {
            Json::Array(a) => a.iter().for_each(|x| self.collect(x)),
            Json::Object(o) => {
                if let Some(g) = o.get("@graph") {
                    self.collect(g);
                }
                let types: Vec<&str> = match o.get("@type") {
                    Some(Json::String(s)) => vec![s],
                    Some(Json::Array(a)) => a.iter().filter_map(Json::as_str).collect(),
                    _ => vec![],
                };
                let Some(t) = types.into_iter().find(|t| LD_ARTICLE_TYPES.contains(t)) else {
                    return;
                };
                // A specific article type beats a generic WebPage seen earlier.
                if self
                    .kind
                    .as_deref()
                    .is_some_and(|k| k != "WebPage" || t == "WebPage")
                {
                    return;
                }
                *self = LinkedData {
                    kind: Some(t.into()),
                    titles: [ld_str(v, "headline"), ld_str(v, "name")]
                        .into_iter()
                        .flatten()
                        .collect(),
                    authors: v.get("author").map(ld_names).unwrap_or_default(),
                    date: ld_str(v, "datePublished").or_else(|| ld_str(v, "dateCreated")),
                    publisher: v
                        .get("publisher")
                        .and_then(|p| ld_names(p).into_iter().next()),
                    description: ld_str(v, "description"),
                };
                self.authors
                    .retain(|a| !a.is_empty() && !a.starts_with("http"));
            }
            _ => {}
        }
    }
}

fn ld_str(v: &Json, k: &str) -> Option<String> {
    let s = match v.get(k)? {
        Json::String(s) => s.as_str(),
        Json::Array(a) => a.first()?.as_str()?,
        Json::Object(o) => o.get("name")?.as_str()?,
        _ => return None,
    };
    Some(collapse_ws(s)).filter(|s| !s.is_empty())
}

fn ld_names(v: &Json) -> Vec<String> {
    match v {
        Json::String(s) => vec![collapse_ws(s)],
        Json::Object(o) => o
            .get("name")
            .and_then(Json::as_str)
            .map(collapse_ws)
            .into_iter()
            .collect(),
        Json::Array(a) => a.iter().flat_map(ld_names).collect(),
        _ => vec![],
    }
}

/// Metadata for an HTML page (fetched, or saved from a browser). Scholarly pages (arXiv id,
/// DOI, or citation_* tags) take the paper path; anything else becomes a web page or post.
pub fn resolve_html(http: &Http, html: &str, url: Option<&str>) -> Result<Resolved> {
    let base = url
        .map(str::to_string)
        .or_else(|| saved_from_url(html))
        .unwrap_or_default();
    let page = Page::parse(html, &base);
    if let Some((id, version)) = page.arxiv() {
        return remote::resolve_arxiv(http, &id, version.as_deref());
    }
    let pdf = page.pdf_url();
    let mut r = if let Some(doi) = page.doi() {
        match remote::resolve_doi(http, &doi) {
            Ok(r) => r,
            Err(e) if matches!(e.code, Code::NotFound | Code::Network) => {
                let mut r = page.paper(&base);
                r.notes.push(format!("DOI lookup failed: {}", e.message));
                r
            }
            Err(e) => return Err(e),
        }
    } else if page.get(CITATION_TITLE).is_some()
        && (!page.all(CITATION_AUTHORS).is_empty() || pdf.is_some())
    {
        page.paper(&base)
    } else {
        return Ok(page.web(url));
    };
    if let Some(p) = pdf {
        r.pdf_urls.retain(|(u, _)| *u != p);
        r.pdf_urls.insert(0, (p, "publisher".into()));
    }
    Ok(r)
}

/// The URL recorded in a saved page: SingleFile header, Chrome/IE "saved from url=", monolith.
pub fn saved_from_url(html: &str) -> Option<String> {
    let head = head(html, 20_000);
    let patterns = [
        re!(r"(?m)^\s*url:\s*(https?://\S+)"),
        re!(r"saved from url=\(\d+\)(https?://[^\s>]+)"),
        re!(r"Saved from (https?://\S+) (?:at|using) "),
    ];
    let c = patterns.iter().find_map(|re| re.captures(head))?;
    Some(c[1].trim_end_matches("-->").into())
}

/// Already a single-file snapshot (SingleFile or monolith)?
pub fn is_single_file(html: &str) -> bool {
    let head = head(html, 5000);
    head.contains("SingleFile") || head.contains("using monolith")
}

/// Did we get a login wall or JS shell instead of the content? (< 500 chars of text)
pub fn looks_empty(html: &str) -> bool {
    let doc = Html::parse_document(html);
    let Some(body) = doc.select(&Selector::parse("body").unwrap()).next() else {
        return true;
    };
    let skip = Selector::parse("script, style, noscript").unwrap();
    let skipped: usize = body
        .select(&skip)
        .flat_map(|e| e.text())
        .map(str::len)
        .sum();
    let total: usize = body.text().map(|t| t.trim().len()).sum();
    total.saturating_sub(skipped) < 500
}

fn host(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    Some(u.host_str()?.trim_start_matches("www.").to_lowercase())
}

fn is_social(url: &str) -> bool {
    const HOSTS: &[&str] = &[
        "twitter.com",
        "x.com",
        "bsky.app",
        "threads.net",
        "threads.com",
        "reddit.com",
        "news.ycombinator.com",
        "facebook.com",
        "instagram.com",
        "tumblr.com",
        "mastodon.social",
    ];
    let social_host = host(url).is_some_and(|h| {
        h.starts_with("mastodon.")
            || HOSTS
                .iter()
                .any(|s| h == *s || h.ends_with(&format!(".{s}")))
    });
    social_host || url.contains("linkedin.com/posts/")
}

/// "Jane Q. Doe", "Ludwig van Beethoven" → a person; "@handle", "Reuters",
/// "Contributors to Wikimedia projects" → a literal name.
fn looks_personal(s: &str) -> bool {
    const PARTICLES: &[&str] = &[
        "van", "von", "de", "der", "den", "da", "di", "du", "la", "le", "del", "dos", "bin", "al",
    ];
    let words: Vec<&str> = s.split_whitespace().collect();
    !s.starts_with('@')
        && (2..=4).contains(&words.len())
        && words
            .iter()
            .all(|w| w.starts_with(char::is_uppercase) || PARTICLES.contains(w))
}

fn truncate_words(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.into();
    }
    let mut out = String::new();
    for w in s.split_whitespace() {
        if out.chars().count() + w.chars().count() + 1 > max {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    out + "…"
}

/// Dates in URL paths: /2024/12/31/, /2024/Dec/31/, /2024-12-31-, /2024/12/.
fn date_from_url(url: &str) -> Option<Date> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let path = reqwest::Url::parse(url).ok()?.path().to_lowercase();
    let c = re!(r"/((?:19|20)\d{2})[/-](0?[1-9]|1[0-2]|jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)(?:[/-](0?[1-9]|[12]\d|3[01]))?(?:[/-]|$)")
        .captures(&path)?;
    let month = match c[2].parse() {
        Ok(m) => m,
        Err(_) => MONTHS.iter().position(|m| *m == &c[2])? as i64 + 1,
    };
    let mut parts = vec![c[1].parse().ok()?, month];
    parts.extend(c.get(3).and_then(|d| d.as_str().parse::<i64>().ok()));
    Some(Date::new(parts))
}

// ---------------- snapshots ----------------

/// The monolith binary, if configured and installed.
pub fn monolith(lib: &Library) -> Option<PathBuf> {
    let m = lib.config.tools.monolith.trim();
    (!m.is_empty())
        .then(|| which(&crate::util::command_path(&lib.root, m)))
        .flatten()
}

pub enum SnapshotInput<'a> {
    /// Fetched HTML; relative assets resolve against `base`.
    Html { html: &'a [u8], base: &'a str },
    /// A page saved on disk; assets next to it are inlined.
    File(&'a Path),
}

/// A single-file HTML snapshot: images and CSS inlined as data: URIs, scripts removed.
pub fn snapshot(lib: &Library, input: SnapshotInput) -> Result<Vec<u8>> {
    let bin = monolith(lib).ok_or_else(|| {
        err!(
            Config,
            "monolith not found ([tools] monolith in stacks.toml)"
        )
    })?;
    let net = &lib.config.network;
    let mut cmd = Command::new(bin);
    cmd.args(["-j", "-a", "-v", "-q", "-M", "-e", "-o", "-"])
        .args(["-t", &net.timeout_secs.to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !net.enabled {
        cmd.arg("-I");
    }
    let output = match input {
        SnapshotInput::File(path) => cmd.arg(path).stdin(Stdio::null()).output()?,
        SnapshotInput::Html { html, base } => {
            let mut child = cmd.args(["-b", base, "-"]).stdin(Stdio::piped()).spawn()?;
            let mut stdin = child.stdin.take().expect("piped stdin");
            let html = html.to_vec();
            // Feed stdin from a thread so a large page can't deadlock against stdout.
            let writer = std::thread::spawn(move || std::io::Write::write_all(&mut stdin, &html));
            let output = child.wait_with_output()?;
            let _ = writer.join();
            output
        }
    };
    if !output.status.success() || output.stdout.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(err!(
            Converter,
            "monolith failed ({}): {}",
            output.status,
            stderr.trim()
        ));
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_ld_blog() {
        let html = r#"<html lang="en"><head><title>Ignored | Site</title>
        <meta property="og:site_name" content="Some Blog">
        <script type="application/ld+json">{"@context":"https://schema.org","@graph":[
          {"@type":"WebPage","name":"page"},
          {"@type":"BlogPosting","headline":"Why Things Happen","datePublished":"2024-03-05T10:00:00Z",
           "author":[{"@type":"Person","name":"Jane Q. Doe"}]}]}</script></head><body></body></html>"#;
        let m = Page::parse(html, "")
            .web(Some("https://blog.example.com/why"))
            .meta;
        assert_eq!(m.title, "Why Things Happen");
        assert_eq!(m.csl_type, "post-weblog");
        assert_eq!(m.author[0].family.as_deref(), Some("Doe"));
        assert_eq!(m.year(), Some(2024));
        assert_eq!(m.container_title.as_deref(), Some("Some Blog"));
        assert_eq!(m.stacks.kind, Kind::Web);
    }

    #[test]
    fn x_post_title() {
        let html = r#"<html><head><title>Jane Doe on X: "Hot take: things are complicated" / X</title></head></html>"#;
        let m = Page::parse(html, "")
            .web(Some("https://x.com/jane/status/123"))
            .meta;
        assert_eq!(m.stacks.kind, Kind::Post);
        assert_eq!(m.csl_type, "post");
        assert_eq!(m.title, "Hot take: things are complicated");
        assert_eq!(m.author[0].family.as_deref(), Some("Doe"));
    }

    #[test]
    fn citation_tags() {
        let html = r#"<html><head><meta name="citation_title" content="A Paper"><meta name="citation_doi" content="10.1234/ABC">
<meta name="citation_author" content="Doe, Jane"><meta name="citation_pdf_url" content="/x.pdf"></head></html>"#;
        let page = Page::parse(html, "https://ex.org/a/b");
        assert_eq!(page.doi().as_deref(), Some("10.1234/abc"));
        assert_eq!(page.pdf_url().as_deref(), Some("https://ex.org/x.pdf"));
        assert_eq!(page.paper("").meta.author[0].given.as_deref(), Some("Jane"));
    }

    #[test]
    fn url_dates() {
        let d = |u: &str| date_from_url(u).map(|d| d.parts().to_vec());
        assert_eq!(
            d("https://a.net/2024/Dec/31/llms/"),
            Some(vec![2024, 12, 31])
        );
        assert_eq!(d("https://a.net/2023/05/post"), Some(vec![2023, 5]));
        assert_eq!(d("https://a.net/posts/12345"), None);
    }

    #[test]
    fn saved_from() {
        let singlefile =
            "<!--\n Page saved with SingleFile \n url: https://a.com/x \n saved date: now\n-->";
        assert_eq!(
            saved_from_url(singlefile).as_deref(),
            Some("https://a.com/x")
        );
        let chrome = "<!-- saved from url=(0017)https://b.com/y -->";
        assert_eq!(saved_from_url(chrome).as_deref(), Some("https://b.com/y"));
    }
}
