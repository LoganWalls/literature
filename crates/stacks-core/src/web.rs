//! Web items: page metadata (OpenGraph, JSON-LD, meta tags), social-post heuristics,
//! URL normalization for dedup, and single-file snapshots via `monolith`.

use crate::config::{resolve_command, which, Config};
use crate::error::{Error, Result};
use crate::meta::{collapse_ws, CslDate, Kind, Name};
use crate::resolve::Resolved;
use serde_json::Value as Json;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Default, Clone)]
pub struct WebMeta {
    pub title: Option<String>,
    pub authors: Vec<String>,
    pub date: Option<String>,
    pub site: Option<String>,
    pub description: Option<String>,
    pub canonical: Option<String>,
    pub language: Option<String>,
    /// schema.org @type of the main entity, if any (BlogPosting, NewsArticle, ...).
    pub ld_type: Option<String>,
    pub og_type: Option<String>,
    /// URL recorded inside a saved page (SingleFile / monolith / browser "save as").
    pub saved_from: Option<String>,
}

pub fn parse_web_meta(html: &str) -> WebMeta {
    let doc = scraper::Html::parse_document(html);
    let mut wm = WebMeta {
        saved_from: saved_from_url(html),
        ..Default::default()
    };
    let sel = |s: &str| scraper::Selector::parse(s).unwrap();

    let mut html_title = None;
    if let Some(t) = doc.select(&sel("title")).next() {
        let t = collapse_ws(&t.text().collect::<String>());
        if !t.is_empty() {
            html_title = Some(t);
        }
    }
    if let Some(h) = doc.select(&sel("html")).next() {
        wm.language = h.value().attr("lang").map(str::to_string);
    }
    if let Some(l) = doc.select(&sel(r#"link[rel="canonical"]"#)).next() {
        wm.canonical = l.value().attr("href").map(str::to_string);
    }

    let mut og_title = None;
    let mut meta_author = Vec::new();
    for el in doc.select(&sel("meta")) {
        let v = el.value();
        let name = v
            .attr("property")
            .or(v.attr("name"))
            .or(v.attr("itemprop"))
            .unwrap_or("")
            .to_lowercase();
        let Some(c) = v.attr("content").map(collapse_ws).filter(|c| !c.is_empty()) else {
            continue;
        };
        match name.as_str() {
            "og:title" | "twitter:title" => {
                og_title.get_or_insert(c);
            }
            "og:site_name" | "application-name" => {
                wm.site.get_or_insert(c);
            }
            "og:description" | "description" | "twitter:description" => {
                wm.description.get_or_insert(c);
            }
            "og:url" => {
                if wm.canonical.is_none() {
                    wm.canonical = Some(c);
                }
            }
            "og:type" => wm.og_type = Some(c),
            "author" | "article:author" | "dc.creator" | "parsely-author" | "sailthru.author" => {
                // article:author is often a profile URL; ignore those.
                if !c.starts_with("http") && !meta_author.contains(&c) {
                    meta_author.push(c);
                }
            }
            "article:published_time"
            | "datepublished"
            | "date"
            | "dc.date"
            | "parsely-pub-date"
            | "pubdate" => {
                wm.date.get_or_insert(c);
            }
            _ => {}
        }
    }

    // JSON-LD: the most specific source when present.
    let mut ld = LdInfo::default();
    for s in doc.select(&sel(r#"script[type="application/ld+json"]"#)) {
        let text: String = s.text().collect();
        if let Ok(v) = serde_json::from_str::<Json>(text.trim()) {
            collect_ld(&v, &mut ld);
        }
    }
    if wm.date.is_none() {
        // <time datetime="..."> inside the article, else anywhere.
        for q in ["article time[datetime]", "time[datetime]"] {
            if let Some(t) = doc.select(&sel(q)).next() {
                wm.date = t.value().attr("datetime").map(str::to_string);
                break;
            }
        }
    }
    wm.ld_type = ld.kind.clone();
    // JSON-LD headline is sometimes a description (Wikipedia); prefer the variant that
    // appears in the page's own title.
    let page_title = og_title.clone().or(html_title.clone()).unwrap_or_default();
    let ld_title = ld
        .titles
        .iter()
        .find(|t| page_title.contains(t.as_str()))
        .or(ld.titles.first())
        .cloned();
    wm.title = ld_title.or(og_title).or(html_title);
    wm.authors = if ld.authors.is_empty() {
        meta_author
    } else {
        ld.authors
    };
    if ld.date.is_some() {
        wm.date = ld.date;
    }
    if wm.site.is_none() {
        wm.site = ld.publisher;
    }
    if wm.description.is_none() {
        wm.description = ld.description;
    }
    wm
}

#[derive(Default)]
struct LdInfo {
    kind: Option<String>,
    /// headline, name
    titles: Vec<String>,
    authors: Vec<String>,
    date: Option<String>,
    publisher: Option<String>,
    description: Option<String>,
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

fn ld_types(v: &Json) -> Vec<String> {
    match v.get("@type") {
        Some(Json::String(s)) => vec![s.clone()],
        Some(Json::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
        _ => vec![],
    }
}

fn ld_str(v: &Json, k: &str) -> Option<String> {
    match v.get(k)? {
        Json::String(s) => Some(collapse_ws(s)).filter(|s| !s.is_empty()),
        Json::Array(a) => a.first().and_then(|x| x.as_str()).map(collapse_ws),
        Json::Object(_) => v
            .get(k)?
            .get("name")
            .and_then(|n| n.as_str())
            .map(collapse_ws),
        _ => None,
    }
}

fn ld_names(v: &Json) -> Vec<String> {
    match v {
        Json::String(s) => vec![collapse_ws(s)],
        Json::Object(_) => v
            .get("name")
            .and_then(|n| n.as_str())
            .map(|n| vec![collapse_ws(n)])
            .unwrap_or_default(),
        Json::Array(a) => a.iter().flat_map(ld_names).collect(),
        _ => vec![],
    }
}

fn collect_ld(v: &Json, out: &mut LdInfo) {
    match v {
        Json::Array(a) => a.iter().for_each(|x| collect_ld(x, out)),
        Json::Object(o) => {
            if let Some(g) = o.get("@graph") {
                collect_ld(g, out);
            }
            let types = ld_types(v);
            let Some(t) = types
                .iter()
                .find(|t| LD_ARTICLE_TYPES.contains(&t.as_str()))
            else {
                return;
            };
            // Prefer a specific article type over a generic WebPage seen earlier.
            let better = match &out.kind {
                None => true,
                Some(k) => k == "WebPage" && t != "WebPage",
            };
            if !better {
                return;
            }
            out.kind = Some(t.clone());
            out.titles = [ld_str(v, "headline"), ld_str(v, "name")]
                .into_iter()
                .flatten()
                .collect();
            out.authors = v.get("author").map(ld_names).unwrap_or_default();
            out.authors
                .retain(|a| !a.is_empty() && !a.starts_with("http"));
            out.date = ld_str(v, "datePublished").or_else(|| ld_str(v, "dateCreated"));
            out.publisher = v
                .get("publisher")
                .and_then(|p| ld_names(p).into_iter().next());
            out.description = ld_str(v, "description");
        }
        _ => {}
    }
}

/// URL recorded in a saved page: SingleFile header, Chrome/IE "saved from url=", monolith.
pub fn saved_from_url(html: &str) -> Option<String> {
    let head = &html[..floor_char(html, 20_000)];
    let pats = [
        r"(?m)^\s*url:\s*(https?://\S+)",            // SingleFile
        r"saved from url=\(\d+\)(https?://[^\s>]+)", // Chrome / IE
        r"Saved from (https?://\S+) (?:at|using) ",  // monolith
    ];
    for p in pats {
        if let Some(c) = regex::Regex::new(p).unwrap().captures(head) {
            return Some(c[1].trim_end_matches("-->").to_string());
        }
    }
    None
}

fn floor_char(s: &str, n: usize) -> usize {
    let mut n = n.min(s.len());
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    n
}

const SOCIAL_HOSTS: &[&str] = &[
    "twitter.com",
    "x.com",
    "bsky.app",
    "threads.net",
    "threads.com",
    "reddit.com",
    "old.reddit.com",
    "news.ycombinator.com",
    "facebook.com",
    "instagram.com",
    "tumblr.com",
    "mastodon.social",
];

fn host(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    Some(u.host_str()?.trim_start_matches("www.").to_lowercase())
}

pub fn is_social(url: &str) -> bool {
    host(url).is_some_and(|h| {
        SOCIAL_HOSTS
            .iter()
            .any(|s| h == *s || h.ends_with(&format!(".{s}")))
            || h.starts_with("mastodon.")
    }) || url.contains("linkedin.com/posts/")
}

/// Normalize a URL for duplicate detection: https, no www, no fragment, no tracking
/// parameters, no trailing slash; twitter.com → x.com.
pub fn normalize_url(s: &str) -> Option<String> {
    let mut u = url::Url::parse(s.trim()).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let _ = u.set_scheme("https");
    let h = u.host_str()?.to_lowercase();
    let h = h.trim_start_matches("www.").trim_start_matches("mobile.");
    let h = match h {
        "twitter.com" => "x.com",
        "old.reddit.com" => "reddit.com",
        other => other,
    }
    .to_string();
    u.set_host(Some(&h)).ok()?;
    u.set_fragment(None);
    let _ = u.set_port(None);
    let keep: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| {
            let k = k.to_lowercase();
            !(k.starts_with("utm_")
                || matches!(
                    k.as_str(),
                    "fbclid"
                        | "gclid"
                        | "ref"
                        | "ref_src"
                        | "ref_url"
                        | "s"
                        | "t"
                        | "si"
                        | "mc_cid"
                        | "mc_eid"
                ))
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if keep.is_empty() {
        u.set_query(None);
    } else {
        u.query_pairs_mut().clear().extend_pairs(keep);
    }
    let path = u.path().to_string();
    if path.len() > 1 && path.ends_with('/') {
        u.set_path(path.trim_end_matches('/'));
    }
    Some(u.to_string())
}

/// "Jane Q. Doe", "Ludwig van Beethoven" → person; "@handle", "Reuters",
/// "Contributors to Wikimedia projects" → literal.
fn looks_personal(s: &str) -> bool {
    const PARTICLES: &[&str] = &[
        "van", "von", "de", "der", "den", "da", "di", "du", "la", "le", "del", "dos", "bin", "al",
    ];
    let words: Vec<&str> = s.split_whitespace().collect();
    !s.starts_with('@')
        && (2..=4).contains(&words.len())
        && words
            .iter()
            .all(|w| w.chars().next().is_some_and(|c| c.is_uppercase()) || PARTICLES.contains(w))
}

fn truncate_words(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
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
    format!("{out}…")
}

/// Build metadata for a non-paper web page or social post.
/// `url` is the address the page was fetched from (or given with a saved file); it takes
/// precedence over the page's canonical link and any "saved from" URL.
pub fn resolve_web(html: &str, url: Option<&str>) -> Resolved {
    let wm = parse_web_meta(html);
    let page_url = url
        .map(str::to_string)
        .or_else(|| wm.canonical.clone().filter(|c| c.starts_with("http")))
        .or_else(|| wm.saved_from.clone());
    let social = page_url.as_deref().is_some_and(is_social)
        || wm.canonical.as_deref().is_some_and(is_social);
    let ld = wm.ld_type.as_deref().unwrap_or("");
    let is_post = social || matches!(ld, "SocialMediaPosting" | "DiscussionForumPosting");

    let mut r = Resolved::default();
    let mut title = wm.title.clone();
    let mut authors = wm.authors.clone();

    if is_post {
        // X/Twitter: `Name on X: "post text" / X`
        let x =
            regex::Regex::new(r#"^(.+?) on (?:X|Twitter): ["“](.*)["”]\s*(?:/ (?:X|Twitter))?$"#)
                .unwrap();
        // Bluesky: og:title "Name (@handle)", post text in og:description
        let bsky = regex::Regex::new(r"^(.*?)\s*\((@[\w.\-]+)\)$").unwrap();
        if let Some(c) = title.as_deref().and_then(|t| x.captures(t)) {
            if authors.is_empty() {
                authors.push(c[1].to_string());
            }
            title = Some(c[2].to_string());
        } else if let Some(c) = title.as_deref().and_then(|t| bsky.captures(t)) {
            if authors.is_empty() {
                let n = c[1].trim();
                authors.push(if n.is_empty() {
                    c[2].to_string()
                } else {
                    n.to_string()
                });
            }
            title = wm.description.clone().or(title);
        }
        title = title.map(|t| truncate_words(&t, 120));
    }

    let title_missing = title.is_none();
    let title = title
        .or_else(|| page_url.clone())
        .unwrap_or_else(|| "Untitled page".into());
    r.meta.title = title;
    r.meta.author = authors
        .iter()
        .map(|a| {
            // Handles and organisation-like names stay literal.
            if !looks_personal(a) {
                Name {
                    literal: Some(a.clone()),
                    ..Default::default()
                }
            } else {
                Name::parse(a)
            }
        })
        .collect();
    r.meta.issued = wm
        .date
        .as_deref()
        .and_then(CslDate::parse)
        .or_else(|| page_url.as_deref().and_then(date_from_url));
    r.meta.container_title = wm
        .site
        .clone()
        .or_else(|| page_url.as_deref().and_then(host));
    r.meta.url = page_url;
    // For posts, the description usually is the post text.
    r.meta.abstract_ = wm.description.clone();
    r.meta.language = wm.language.clone();
    r.meta.csl_type = match (is_post, ld) {
        (true, _) => "post",
        (_, "BlogPosting" | "LiveBlogPosting") => "post-weblog",
        (_, t) if t.ends_with("NewsArticle") => "article-newspaper",
        _ => "webpage",
    }
    .into();
    let today = chrono::Utc::now().date_naive();
    let mut accessed = toml::Table::new();
    accessed.insert(
        "date-parts".into(),
        toml::Value::Array(vec![toml::Value::Array(
            [
                today.format("%Y").to_string(),
                today.format("%m").to_string(),
                today.format("%d").to_string(),
            ]
            .iter()
            .map(|p| toml::Value::Integer(p.parse().unwrap()))
            .collect(),
        )]),
    );
    r.meta
        .extra
        .insert("accessed".into(), toml::Value::Table(accessed));
    r.kind = if is_post { Kind::Post } else { Kind::Web };
    r.needs_review = title_missing || (is_post && r.meta.author.is_empty());
    r.notes.push(format!(
        "web {} (metadata from {})",
        if is_post { "post" } else { "page" },
        if wm.ld_type.is_some() {
            "JSON-LD/OpenGraph"
        } else {
            "OpenGraph/meta tags"
        }
    ));
    r
}

/// Dates in URL paths: /2024/12/31/, /2024/Dec/31/, /2024-12-31-, /2024/12/.
pub fn date_from_url(url: &str) -> Option<CslDate> {
    let path = url::Url::parse(url).ok()?.path().to_lowercase();
    let re = regex::Regex::new(
        r"/((?:19|20)\d{2})[/-](0?[1-9]|1[0-2]|jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)(?:[/-](0?[1-9]|[12]\d|3[01]))?(?:[/-]|$)",
    )
    .unwrap();
    let c = re.captures(&path)?;
    let y: i64 = c[1].parse().ok()?;
    let m: i64 = match &c[2] {
        m if m.chars().all(|c| c.is_ascii_digit()) => m.parse().ok()?,
        m => {
            [
                "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
            ]
            .iter()
            .position(|x| x == &m)? as i64
                + 1
        }
    };
    let mut parts = vec![y, m];
    if let Some(d) = c.get(3).and_then(|d| d.as_str().parse().ok()) {
        parts.push(d);
    }
    Some(CslDate::from_ymd(parts))
}

/// Heuristic: did we get a login wall / JS shell instead of the content?
pub fn looks_empty(html: &str) -> bool {
    let doc = scraper::Html::parse_document(html);
    let body = scraper::Selector::parse("body").unwrap();
    let skip = scraper::Selector::parse("script, style, noscript").unwrap();
    let Some(b) = doc.select(&body).next() else {
        return true;
    };
    let skipped: usize = b
        .select(&skip)
        .map(|e| e.text().map(|t| t.len()).sum::<usize>())
        .sum();
    let total: usize = b.text().map(|t| t.trim().len()).sum();
    total.saturating_sub(skipped) < 500
}

pub enum SnapInput<'a> {
    /// HTML already fetched; monolith reads it from stdin and resolves assets against `base`.
    Html { html: &'a [u8], base: &'a str },
    /// A saved page on disk (assets relative to it are inlined).
    File(&'a Path),
}

/// Is monolith configured and installed?
pub fn monolith_path(cfg: &Config, root: &Path) -> Option<std::path::PathBuf> {
    let m = cfg.tools.monolith.trim();
    if m.is_empty() {
        return None;
    }
    which(&resolve_command(root, m))
}

/// Make a single-file HTML snapshot (images/CSS inlined as data: URIs, scripts removed).
pub fn snapshot(cfg: &Config, root: &Path, input: SnapInput) -> Result<Vec<u8>> {
    let bin = monolith_path(cfg, root)
        .ok_or_else(|| Error::config("monolith not found ([tools] monolith in stacks.toml)"))?;
    let mut cmd = Command::new(bin);
    cmd.args(["-j", "-a", "-v", "-q", "-M", "-e"])
        .args(["-t", &cfg.network.timeout_secs.to_string()])
        .args(["-u", &cfg.network.user_agent])
        .args(["-o", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !cfg.network.enabled {
        cmd.arg("-I");
    }
    let output = match input {
        SnapInput::Html { html, base } => {
            cmd.args(["-b", base, "-"]).stdin(Stdio::piped());
            let mut child = cmd.spawn()?;
            {
                use std::io::Write;
                let mut stdin = child.stdin.take().unwrap();
                let data = html.to_vec();
                // Write on a thread so a large page can't deadlock against stdout.
                let t = std::thread::spawn(move || stdin.write_all(&data));
                let out = child.wait_with_output()?;
                let _ = t.join();
                out
            }
        }
        SnapInput::File(p) => {
            cmd.arg(p).stdin(Stdio::null());
            cmd.output()?
        }
    };
    if !output.status.success() || output.stdout.is_empty() {
        return Err(Error::converter(format!(
            "monolith failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(output.stdout)
}

/// Already a single-file snapshot (SingleFile / monolith)? Then store it as-is.
pub fn is_single_file(html: &str) -> bool {
    let head = &html[..floor_char(html, 5000)];
    head.contains("SingleFile") || head.contains("using monolith")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_urls() {
        assert_eq!(
            normalize_url("http://www.example.com/a/b/?utm_source=x&id=3#frag").as_deref(),
            Some("https://example.com/a/b?id=3")
        );
        assert_eq!(
            normalize_url("https://twitter.com/user/status/1?s=20").as_deref(),
            Some("https://x.com/user/status/1")
        );
        assert_eq!(
            normalize_url("https://example.com/").as_deref(),
            Some("https://example.com/")
        );
    }

    #[test]
    fn json_ld_blog() {
        let html = r#"<html lang="en"><head><title>Ignored | Site</title>
        <meta property="og:site_name" content="Some Blog">
        <script type="application/ld+json">{"@context":"https://schema.org","@graph":[
          {"@type":"WebPage","name":"page"},
          {"@type":"BlogPosting","headline":"Why Things Happen","datePublished":"2024-03-05T10:00:00Z",
           "author":[{"@type":"Person","name":"Jane Q. Doe"}]}]}</script></head><body></body></html>"#;
        let r = resolve_web(html, Some("https://blog.example.com/why"));
        assert_eq!(r.meta.title, "Why Things Happen");
        assert_eq!(r.meta.csl_type, "post-weblog");
        assert_eq!(r.meta.author[0].family.as_deref(), Some("Doe"));
        assert_eq!(r.meta.year(), Some(2024));
        assert_eq!(r.meta.container_title.as_deref(), Some("Some Blog"));
        assert_eq!(r.kind, Kind::Web);
    }

    #[test]
    fn x_post_title() {
        let html = r#"<html><head><title>Jane Doe on X: "Hot take: things are complicated" / X</title></head></html>"#;
        let r = resolve_web(html, Some("https://x.com/jane/status/123"));
        assert_eq!(r.kind, Kind::Post);
        assert_eq!(r.meta.csl_type, "post");
        assert_eq!(r.meta.title, "Hot take: things are complicated");
        assert_eq!(r.meta.author[0].family.as_deref(), Some("Doe"));
    }

    #[test]
    fn url_dates() {
        let d = |u: &str| date_from_url(u).map(|d| d.date_parts[0].clone());
        assert_eq!(
            d("https://a.net/2024/Dec/31/llms/"),
            Some(vec![2024, 12, 31])
        );
        assert_eq!(d("https://a.net/2023/05/post"), Some(vec![2023, 5]));
        assert_eq!(d("https://a.net/posts/12345"), None);
    }

    #[test]
    fn saved_from() {
        assert_eq!(
            saved_from_url(
                "<!--\n Page saved with SingleFile \n url: https://a.com/x \n saved date: now\n-->"
            )
            .as_deref(),
            Some("https://a.com/x")
        );
        assert_eq!(
            saved_from_url("<!-- saved from url=(0017)https://b.com/y -->").as_deref(),
            Some("https://b.com/y")
        );
    }
}
