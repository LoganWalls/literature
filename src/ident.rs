//! Recognizing and normalizing identifiers: DOIs, arXiv ids, URLs, titles.

use reqwest::Url;
use std::path::PathBuf;

/// What the user passed to `add`.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    Doi(String),
    /// arXiv id without version, plus an explicit version ("v2") if given.
    Arxiv {
        id: String,
        version: Option<String>,
    },
    Url(String),
    File(PathBuf),
}

pub fn detect(input: &str) -> Option<Input> {
    let s = input.trim();
    let path = match (s.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(s),
    };
    if path.is_file() {
        return Some(Input::File(path));
    }
    let arxiv = parse_arxiv(s).or_else(|| {
        let id = arxiv_from_doi(&normalize_doi(s)?)?;
        parse_arxiv(&id)
    });
    if let Some((id, version)) = arxiv {
        return Some(Input::Arxiv { id, version });
    }
    if let Some(d) = normalize_doi(s) {
        return Some(Input::Doi(d));
    }
    crate::util::is_http(s).then(|| Input::Url(s.into()))
}

/// Normalize a DOI: strip `doi:` / resolver prefixes, lowercase, trim trailing punctuation.
pub fn normalize_doi(s: &str) -> Option<String> {
    let c = re!(r"(?i)^(?:doi:\s*|https?://(?:dx\.)?doi\.org/)?(10\.\d{4,9}/\S+)$")
        .captures(s.trim())?;
    let d = c[1]
        .trim_end_matches(['.', ',', ';', ')', ']'])
        .to_lowercase();
    Some(d.replace("%2f", "/"))
}

/// Parse an arXiv id or abs/pdf/html URL ("2610.29162v2", "arXiv:hep-th/9901001",
/// "https://arxiv.org/pdf/2610.29162v2.pdf") into (id, version).
pub fn parse_arxiv(s: &str) -> Option<(String, Option<String>)> {
    const ID: &str = r"(\d{4}\.\d{4,5}|[a-z\-]+(?:\.[A-Z]{2})?/\d{7})(v\d+)?";
    let bare = re!(&format!(r"^(?i:arxiv:)?{ID}$"));
    let url = re!(&format!(
        r"^https?://(?:www\.|export\.)?arxiv\.org/(?:abs|pdf|html)/{ID}(?:\.pdf)?/?(?:[?#].*)?$"
    ));
    let s = s.trim();
    let c = bare.captures(s).or_else(|| url.captures(s))?;
    Some((c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())))
}

/// arXiv's DOIs (`10.48550/arxiv.<id>`) map back to arXiv ids.
pub fn arxiv_from_doi(doi: &str) -> Option<String> {
    doi.to_lowercase()
        .strip_prefix("10.48550/arxiv.")
        .map(str::to_string)
}

pub fn arxiv_doi(id: &str) -> String {
    format!("10.48550/arxiv.{}", id.to_lowercase())
}

/// The first DOI and the first arXiv id mentioned in free text (a PDF's first pages).
pub fn sniff(text: &str) -> (Option<String>, Option<String>) {
    let doi = re!(r#"(?i)\b(10\.\d{4,9}/[^\s"<>\]\[]+)"#)
        .captures(text)
        .map(|c| {
            c[1].trim_end_matches(['.', ',', ';', ')', ']', '}', '\''])
                .to_lowercase()
        });
    let arxiv = re!(r"(?i)arxiv:\s*(\d{4}\.\d{4,5})(v\d+)?")
        .captures(text)
        .map(|c| c[1].to_string());
    (doi, arxiv)
}

/// Lowercase ASCII words separated by single spaces, for comparing titles.
pub fn norm_title(t: &str) -> String {
    let ascii = deunicode::deunicode(t).to_lowercase();
    let words: String = ascii
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect();
    crate::util::collapse_ws(&words)
}

/// Normalize a URL for duplicate detection: https, no www/mobile, no fragment, port or
/// tracking parameters, no trailing slash; twitter.com → x.com, old.reddit.com → reddit.com.
pub fn normalize_url(s: &str) -> Option<String> {
    let mut u = Url::parse(s.trim()).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    u.set_scheme("https").ok()?;
    let host = u.host_str()?.to_lowercase();
    let host = host
        .trim_start_matches("www.")
        .trim_start_matches("mobile.");
    let host = match host {
        "twitter.com" => "x.com",
        "old.reddit.com" => "reddit.com",
        h => h,
    }
    .to_string();
    u.set_host(Some(&host)).ok()?;
    u.set_port(None).ok()?;
    u.set_fragment(None);
    let tracking = |k: &str| {
        let k = k.to_lowercase();
        k.starts_with("utm_")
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
            )
    };
    let keep: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| !tracking(k))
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
    Some(u.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arxiv(id: &str, v: Option<&str>) -> Option<Input> {
        Some(Input::Arxiv {
            id: id.into(),
            version: v.map(Into::into),
        })
    }

    #[test]
    fn detects() {
        assert_eq!(
            detect("https://arxiv.org/abs/2610.29162"),
            arxiv("2610.29162", None)
        );
        assert_eq!(
            detect("https://arxiv.org/pdf/2610.29162v3.pdf"),
            arxiv("2610.29162", Some("v3"))
        );
        assert_eq!(
            detect("arXiv:1706.03762v7"),
            arxiv("1706.03762", Some("v7"))
        );
        assert_eq!(detect("hep-th/9901001"), arxiv("hep-th/9901001", None));
        assert_eq!(
            detect("10.48550/arXiv.1706.03762"),
            arxiv("1706.03762", None)
        );
        assert_eq!(
            detect("https://doi.org/10.1007/BF00122574"),
            Some(Input::Doi("10.1007/bf00122574".into()))
        );
        assert!(matches!(
            detect("https://example.com/post"),
            Some(Input::Url(_))
        ));
        assert_eq!(detect("not an id"), None);
    }

    #[test]
    fn sniffs() {
        let (d, a) =
            sniff("Journal of X https://doi.org/10.1037/xge0001234. arXiv:2512.24601v2 [cs.CL]");
        assert_eq!(d.as_deref(), Some("10.1037/xge0001234"));
        assert_eq!(a.as_deref(), Some("2512.24601"));
    }

    #[test]
    fn normalizes_urls() {
        let n = |s| normalize_url(s);
        assert_eq!(
            n("http://www.example.com/a/b/?utm_source=x&id=3#frag").as_deref(),
            Some("https://example.com/a/b?id=3")
        );
        assert_eq!(
            n("https://twitter.com/user/status/1?s=20").as_deref(),
            Some("https://x.com/user/status/1")
        );
        assert_eq!(
            n("https://example.com/").as_deref(),
            Some("https://example.com/")
        );
        assert_eq!(n("ftp://example.com/"), None);
    }
}
