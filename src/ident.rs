//! Recognizing and normalizing identifiers: DOIs, arXiv ids, PubMed ids, ISBNs, URLs, titles.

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
    Pmid(String),
    /// As ISBN-13.
    Isbn(String),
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
    if let Some(p) = parse_pmid(s) {
        return Some(Input::Pmid(p));
    }
    if let Some(i) = parse_isbn(s) {
        return Some(Input::Isbn(i));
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

/// A PubMed id: "pmid:31452104", "PMID 31452104", or a PubMed address.
pub fn parse_pmid(s: &str) -> Option<String> {
    let c = re!(
        r"(?i)^(?:pmid:?\s*|https?://(?:pubmed\.ncbi\.nlm\.nih\.gov/|(?:www\.)?ncbi\.nlm\.nih\.gov/pubmed/))(\d{1,9})/?(?:[?#].*)?$"
    )
    .captures(s.trim())?;
    Some(c[1].to_string())
}

/// An ISBN-10 or ISBN-13 with a valid check digit, with or without hyphens, spaces or an
/// "ISBN" label, as ISBN-13.
pub fn parse_isbn(s: &str) -> Option<String> {
    let s = re!(r"(?i)^isbn(?:-1[03])?:?\s*").replace(s.trim(), "");
    if !re!(r"^\d[\d\- ]{8,15}[\dXx]$").is_match(&s) {
        return None;
    }
    let d: Vec<u32> = (s.chars())
        .filter_map(|c| match c {
            'X' | 'x' => Some(10),
            c => c.to_digit(10),
        })
        .collect();
    let isbn13 = |first12: &[u32]| {
        let sum: u32 = (first12.iter().enumerate())
            .map(|(i, x)| if i % 2 == 0 { *x } else { 3 * x })
            .sum();
        let digits: String = first12.iter().map(u32::to_string).collect();
        format!("{digits}{}", (10 - sum % 10) % 10)
    };
    let only_last_x = d
        .iter()
        .position(|&x| x == 10)
        .is_none_or(|i| i == 9 && d.len() == 10);
    match d.len() {
        10 if only_last_x => {
            let sum: u32 = d.iter().enumerate().map(|(i, x)| (10 - i as u32) * x).sum();
            sum.is_multiple_of(11)
                .then(|| isbn13(&[&[9, 7, 8], &d[..9]].concat()))
        }
        13 if !d.contains(&10) && matches!(d[..3], [9, 7, 8] | [9, 7, 9]) => {
            let isbn = isbn13(&d[..12]);
            isbn.ends_with(&d[12].to_string()).then_some(isbn)
        }
        _ => None,
    }
}

/// Every valid ISBN in a free-text field such as CSL's `ISBN`, as ISBN-13.
pub fn isbns_in(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for isbn in re!(r"\d[\d\-]{8,16}[\dXx]")
        .find_iter(text)
        .filter_map(|m| parse_isbn(m.as_str()))
    {
        if !out.contains(&isbn) {
            out.push(isbn);
        }
    }
    out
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

/// The DOIs (in order, without repeats) and the first arXiv id mentioned in free text.
pub fn sniff(text: &str) -> (Vec<String>, Option<String>) {
    let mut dois: Vec<String> = Vec::new();
    for c in re!(r#"(?i)\b(10\.\d{4,9}/[^\s"<>\]\[]+)"#).captures_iter(text) {
        let d = c[1]
            .trim_end_matches(['.', ',', ';', ')', ']', '}', '\''])
            .to_lowercase();
        if !dois.contains(&d) {
            dois.push(d);
        }
    }
    let arxiv = re!(r"(?i)arxiv:\s*(\d{4}\.\d{4,5})(v\d+)?")
        .captures(text)
        .map(|c| c[1].to_string());
    (dois, arxiv)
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
/// tracking parameters, no trailing slash.
pub fn normalize_url(s: &str) -> Option<String> {
    let mut u = Url::parse(s.trim()).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    u.set_scheme("https").ok()?;
    let host = u.host_str()?.to_lowercase();
    let host = host
        .trim_start_matches("www.")
        .trim_start_matches("mobile.")
        .to_string();
    u.set_host(Some(&host)).ok()?;
    u.set_port(None).ok()?;
    u.set_fragment(None);
    let tracking = |k: &str| {
        let k = k.to_lowercase();
        k.starts_with("utm_")
            || matches!(
                k.as_str(),
                "fbclid" | "gclid" | "ref" | "ref_src" | "ref_url" | "si" | "mc_cid" | "mc_eid"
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
        assert_eq!(
            detect("https://pubmed.ncbi.nlm.nih.gov/31452104/"),
            Some(Input::Pmid("31452104".into()))
        );
        assert_eq!(
            detect("ISBN 0-262-51087-1"),
            Some(Input::Isbn("9780262510875".into()))
        );
    }

    #[test]
    fn pubmed_ids() {
        for s in [
            "pmid:31452104",
            "PMID 31452104",
            "https://www.ncbi.nlm.nih.gov/pubmed/31452104",
            "https://pubmed.ncbi.nlm.nih.gov/31452104/?from=x",
        ] {
            assert_eq!(parse_pmid(s).as_deref(), Some("31452104"), "{s}");
        }
        assert_eq!(parse_pmid("31452104"), None);
        assert_eq!(parse_pmid("https://pubmed.ncbi.nlm.nih.gov/?term=x"), None);
    }

    #[test]
    fn isbns() {
        let p = |s| parse_isbn(s);
        assert_eq!(p("978-0-262-03561-3").as_deref(), Some("9780262035613"));
        assert_eq!(p("0262035618").as_deref(), Some("9780262035613"));
        assert_eq!(p("isbn: 080442957X").as_deref(), Some("9780804429573"));
        assert_eq!(p("0262035619"), None, "bad check digit");
        assert_eq!(p("9780262035614"), None, "bad check digit");
        assert_eq!(p("1234567890123"), None, "not 978/979");
        assert_eq!(p("08044X957X"), None, "X only as the last digit");
        assert_eq!(
            isbns_in("9780521770590 (hbk.); 0-521-77924-3 9780521770590"),
            ["9780521770590", "9780521779241"]
        );
    }

    #[test]
    fn sniffs() {
        let (d, a) = sniff(
            "Journal of X https://doi.org/10.1037/xge0001234. arXiv:2512.24601v2 [cs.CL] \
             cites 10.1000/other and 10.1037/XGE0001234 again",
        );
        assert_eq!(d, ["10.1037/xge0001234", "10.1000/other"]);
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
            n("https://mobile.example.com/p?fbclid=1&s=20").as_deref(),
            Some("https://example.com/p?s=20")
        );
        assert_eq!(
            n("https://example.com/").as_deref(),
            Some("https://example.com/")
        );
        assert_eq!(n("ftp://example.com/"), None);
    }
}
