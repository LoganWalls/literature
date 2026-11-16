use crate::error::{Error, Result};
use crate::meta::Meta;

const STOPWORDS: &[&str] = &[
    "a", "an", "the", "on", "of", "in", "for", "and", "or", "to", "with", "at", "by", "from", "is",
    "are", "toward", "towards", "into", "via", "as", "its", "it's",
];

pub fn slug_word(s: &str) -> String {
    deunicode::deunicode(s)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_lowercase()
}

fn first_significant_word(title: &str) -> String {
    title
        .split(|c: char| c.is_whitespace() || c == '-' || c == ':' || c == '/')
        .map(slug_word)
        .find(|w| !w.is_empty() && !STOPWORDS.contains(&w.as_str()))
        .unwrap_or_default()
}

/// Base citekey (no collision suffix) from metadata and a format string.
pub fn base_key(meta: &Meta, format: &str) -> String {
    let author = meta
        .author
        .first()
        .and_then(|a| {
            a.family_or_literal()
                .map(str::to_string)
                .or_else(|| Some(a.display()))
        })
        // Multi-word family names are joined: "van Dijk" -> "vandijk".
        .map(|s| slug_word(&s))
        .filter(|s| !s.is_empty())
        // No author (e.g. web pages): fall back to the container (site/journal) name.
        .or_else(|| meta.container_title.as_deref().map(slug_word))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "anon".into());
    let year = meta
        .year()
        .map(|y| y.to_string())
        .unwrap_or_else(|| "nd".into());
    let title = first_significant_word(&meta.title);
    let key = format
        .replace("{author}", &author)
        .replace("{year}", &year)
        .replace("{title}", &title);
    let key: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if key.is_empty() {
        "item".into()
    } else {
        key
    }
}

/// Pick a free key: base, then base + a, b, ..., z, aa, ab, ...
pub fn unique_key(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    for n in 0.. {
        let suffix = suffix(n);
        let k = format!("{base}{suffix}");
        if !taken(&k) {
            return k;
        }
    }
    unreachable!()
}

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

/// Validate a user-supplied citekey (used as a folder name).
pub fn validate(key: &str) -> Result<()> {
    let ok = !key.is_empty()
        && key.len() <= 128
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        && !key.starts_with('.');
    if ok {
        Ok(())
    } else {
        Err(Error::invalid(format!(
            "invalid citekey '{key}': use ASCII letters, digits, '-', '_', '.' (not leading)"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::{CslDate, Name};

    #[test]
    fn keys() {
        let m = Meta {
            title: "Attention Is All You Need".into(),
            author: vec![Name::parse("Ashish Vaswani")],
            issued: Some(CslDate::from_ymd(vec![2017])),
            ..Default::default()
        };
        assert_eq!(
            base_key(&m, "{author}{year}{title}"),
            "vaswani2017attention"
        );
        let m2 = Meta {
            title: "The Müller-Lyer illusion".into(),
            author: vec![Name::parse("Jörg Müller")],
            ..m
        };
        assert_eq!(base_key(&m2, "{author}{year}{title}"), "muller2017muller");
    }

    #[test]
    fn suffixes() {
        assert_eq!(suffix(0), "a");
        assert_eq!(suffix(25), "z");
        assert_eq!(suffix(26), "aa");
        let taken = ["k", "ka"];
        assert_eq!(unique_key("k", |s| taken.contains(&s)), "kb");
    }
}
