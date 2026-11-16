//! Citekeys (`vaswani2017attention`): item folder names, generated from metadata.

use crate::error::Result;
use crate::meta::Meta;

const STOPWORDS: &[&str] = &[
    "a", "an", "the", "on", "of", "in", "for", "and", "or", "to", "with", "at", "by", "from", "is",
    "are", "toward", "towards", "into", "via", "as", "its", "it's",
];

/// Lowercase ASCII letters and digits only: "Müller-Lyer" → "mullerlyer".
fn slug(s: &str) -> String {
    deunicode::deunicode(s)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_lowercase()
}

/// Citekey without collision suffix, from a format with {author} {year} {title}.
pub fn base_key(meta: &Meta, format: &str) -> String {
    // Long organisation names ("Contributors to Wikimedia projects") make poor keys; fall
    // back to a short container (site/journal) name, else the domain ("en.wikipedia.org" →
    // "wikipedia").
    let short = |s: &&str| s.split_whitespace().count() < 3;
    let author = meta
        .author
        .first()
        .filter(|a| a.family.is_some() || a.literal.as_deref().is_none_or(|l| short(&l)))
        .map(|a| slug(&a.short()))
        .filter(|s| !s.is_empty())
        .or_else(|| meta.container_title.as_deref().filter(short).map(slug))
        .filter(|s| !s.is_empty())
        .or_else(|| meta.url.as_deref().and_then(domain_label))
        .unwrap_or_else(|| "anon".into());
    let author: String = author.chars().take(24).collect();
    let year = meta.year().map_or("nd".into(), |y| y.to_string());
    let title = meta
        .title
        .split(|c: char| c.is_whitespace() || matches!(c, '-' | ':' | '/'))
        .map(slug)
        .find(|w| !w.is_empty() && !STOPWORDS.contains(&w.as_str()))
        .unwrap_or_default();
    let key: String = format
        .replace("{author}", &author)
        .replace("{year}", &year)
        .replace("{title}", &title)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    if key.is_empty() {
        "item".into()
    } else {
        key
    }
}

/// Main label of a URL's host, skipping the TLD and generic second levels (co.uk, com.au).
fn domain_label(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    let labels: Vec<&str> = u.host_str()?.split('.').collect();
    let mut i = labels.len().checked_sub(2)?;
    while i > 0
        && matches!(
            labels[i],
            "co" | "com" | "ac" | "org" | "net" | "gov" | "edu"
        )
    {
        i -= 1;
    }
    Some(slug(labels[i])).filter(|s| !s.is_empty())
}

/// The first free key among base, base+a, ..., base+z, base+aa, ...
pub fn unique_key(base: &str, taken: impl Fn(&str) -> bool) -> String {
    (0..)
        .map(|n| {
            if n == 0 {
                base.to_string()
            } else {
                format!("{base}{}", suffix(n - 1))
            }
        })
        .find(|k| !taken(k))
        .unwrap()
}

/// 0 → a, 25 → z, 26 → aa, ...
fn suffix(mut n: usize) -> String {
    let mut s = Vec::new();
    loop {
        s.push(b'a' + (n % 26) as u8);
        if n < 26 {
            break;
        }
        n = n / 26 - 1;
    }
    s.reverse();
    String::from_utf8(s).unwrap()
}

/// Check a user-supplied citekey (it becomes a folder name).
pub fn validate(key: &str) -> Result<()> {
    let ok = !key.is_empty()
        && key.len() <= 128
        && !key.starts_with('.')
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(err!(
            InvalidInput,
            "invalid citekey '{key}': use ASCII letters, digits, '-', '_', '.' (not leading)"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::{Date, Name};

    #[test]
    fn keys() {
        let m = Meta {
            title: "Attention Is All You Need".into(),
            author: vec![Name::parse("Ashish Vaswani")],
            issued: Some(Date::new(vec![2017])),
            ..Meta::default()
        };
        assert_eq!(
            base_key(&m, "{author}{year}{title}"),
            "vaswani2017attention"
        );
        let m = Meta {
            title: "The Müller-Lyer illusion".into(),
            author: vec![Name::parse("Jörg Müller")],
            ..m
        };
        assert_eq!(base_key(&m, "{author}{year}{title}"), "muller2017muller");
        let m = Meta {
            title: "Loss aversion".into(),
            author: vec![Name::literal("Contributors to Wikimedia projects")],
            url: Some("https://en.wikipedia.org/wiki/Loss_aversion".into()),
            issued: None,
            ..m
        };
        assert_eq!(base_key(&m, "{author}{year}{title}"), "wikipediandloss");
    }

    #[test]
    fn domains() {
        assert_eq!(
            domain_label("https://www.bbc.co.uk/news").as_deref(),
            Some("bbc")
        );
    }

    #[test]
    fn suffixes() {
        assert_eq!(
            (suffix(0), suffix(25), suffix(26)),
            ("a".into(), "z".into(), "aa".into())
        );
        let taken = ["k", "ka"];
        assert_eq!(unique_key("k", |s| taken.contains(&s)), "kb");
    }
}
