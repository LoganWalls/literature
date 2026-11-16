//! Identifier detection and normalization.

use regex::Regex;
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    Doi(String),
    /// arXiv id without version, plus optional explicit version ("v2").
    Arxiv {
        id: String,
        version: Option<String>,
    },
    Url(String),
    File(PathBuf),
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

static DOI_RE: OnceLock<Regex> = OnceLock::new();
static ARXIV_RE: OnceLock<Regex> = OnceLock::new();
static ARXIV_OLD_RE: OnceLock<Regex> = OnceLock::new();
static ARXIV_URL_RE: OnceLock<Regex> = OnceLock::new();
static DOI_IN_TEXT: OnceLock<Regex> = OnceLock::new();
static ARXIV_IN_TEXT: OnceLock<Regex> = OnceLock::new();

/// Normalize a DOI: strip prefixes, lowercase, trim trailing punctuation.
pub fn normalize_doi(s: &str) -> Option<String> {
    let r = re(
        &DOI_RE,
        r"(?i)^(?:doi:\s*|https?://(?:dx\.)?doi\.org/)?(10\.\d{4,9}/\S+)$",
    );
    let c = r.captures(s.trim())?;
    let d = c[1]
        .trim_end_matches(['.', ',', ';', ')', ']'])
        .to_lowercase();
    Some(d.replace("%2f", "/"))
}

/// Parse a bare arXiv id ("2610.29162", "2610.29162v2", "arXiv:2610.29162", "hep-th/9901001").
pub fn parse_arxiv(s: &str) -> Option<(String, Option<String>)> {
    let s = s.trim();
    let s = s
        .strip_prefix("arXiv:")
        .or_else(|| s.strip_prefix("arxiv:"))
        .unwrap_or(s);
    let new = re(&ARXIV_RE, r"^(\d{4}\.\d{4,5})(v\d+)?$");
    let old = re(&ARXIV_OLD_RE, r"^([a-z\-]+(?:\.[A-Z]{2})?/\d{7})(v\d+)?$");
    let c = new.captures(s).or_else(|| old.captures(s))?;
    Some((c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())))
}

pub fn parse_arxiv_url(s: &str) -> Option<(String, Option<String>)> {
    let r = re(
        &ARXIV_URL_RE,
        r"^https?://(?:www\.|export\.)?arxiv\.org/(?:abs|pdf|html)/([a-z\-]+(?:\.[A-Z]{2})?/\d{7}|\d{4}\.\d{4,5})(v\d+)?(?:\.pdf)?/?(?:[?#].*)?$",
    );
    let c = r.captures(s.trim())?;
    Some((c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())))
}

/// arXiv DOIs (10.48550/arXiv.XXXX) map back to arXiv ids.
pub fn arxiv_from_doi(doi: &str) -> Option<String> {
    let d = doi.to_lowercase();
    d.strip_prefix("10.48550/arxiv.").map(|s| s.to_string())
}

pub fn detect(input: &str) -> Option<Input> {
    let s = input.trim();
    let p = PathBuf::from(shellexpand(s));
    if p.is_file() {
        return Some(Input::File(p));
    }
    if let Some((id, version)) = parse_arxiv(s).or_else(|| parse_arxiv_url(s)) {
        return Some(Input::Arxiv { id, version });
    }
    if let Some(d) = normalize_doi(s) {
        if let Some(id) = arxiv_from_doi(&d) {
            if let Some((id, version)) = parse_arxiv(&id) {
                return Some(Input::Arxiv { id, version });
            }
        }
        return Some(Input::Doi(d));
    }
    if s.starts_with("http://") || s.starts_with("https://") {
        return Some(Input::Url(s.to_string()));
    }
    None
}

fn shellexpand(s: &str) -> String {
    match (s.strip_prefix("~/"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) => format!("{home}/{rest}"),
        _ => s.to_string(),
    }
}

/// Find identifiers in free text (first pages of a PDF). Returns (doi, arxiv).
pub fn sniff(text: &str) -> (Option<String>, Option<String>) {
    let doi_re = re(&DOI_IN_TEXT, r#"(?i)\b(10\.\d{4,9}/[^\s"<>\]\[]+)"#);
    let ax_re = re(&ARXIV_IN_TEXT, r"(?i)arxiv:\s*(\d{4}\.\d{4,5})(v\d+)?");
    let doi = doi_re.captures(text).map(|c| {
        c[1].trim_end_matches(['.', ',', ';', ')', ']', '}', '\''])
            .to_lowercase()
    });
    let arxiv = ax_re.captures(text).map(|c| c[1].to_string());
    (doi, arxiv)
}

/// Normalize a title for duplicate detection.
pub fn norm_title(t: &str) -> String {
    deunicode::deunicode(t)
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Token-set similarity between two titles (0..1).
pub fn title_similarity(a: &str, b: &str) -> f64 {
    let a: std::collections::HashSet<String> =
        norm_title(a).split(' ').map(str::to_string).collect();
    let b: std::collections::HashSet<String> =
        norm_title(b).split(' ').map(str::to_string).collect();
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(&b).count() as f64;
    let union = a.union(&b).count() as f64;
    inter / union
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects() {
        assert_eq!(
            detect("https://arxiv.org/abs/2610.29162"),
            Some(Input::Arxiv {
                id: "2610.29162".into(),
                version: None
            })
        );
        assert_eq!(
            detect("arXiv:1706.03762v7"),
            Some(Input::Arxiv {
                id: "1706.03762".into(),
                version: Some("v7".into())
            })
        );
        assert_eq!(
            detect("https://doi.org/10.1007/BF00122574"),
            Some(Input::Doi("10.1007/bf00122574".into()))
        );
        assert_eq!(
            detect("10.48550/arXiv.1706.03762"),
            Some(Input::Arxiv {
                id: "1706.03762".into(),
                version: None
            })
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
}
