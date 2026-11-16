//! Citation exports generated from `meta.toml`: BibTeX and CSL-JSON.

use crate::error::Result;
use crate::meta::{Meta, Name};
use serde_json::Value as Json;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Bibtex,
    CslJson,
}

impl Format {
    pub fn parse(s: &str) -> Result<Format> {
        match s.to_lowercase().as_str() {
            "bibtex" | "bib" | "biblatex" => Ok(Format::Bibtex),
            "csl-json" | "csl" | "json" => Ok(Format::CslJson),
            _ => Err(err!(
                InvalidInput,
                "unknown export format '{s}' (bibtex|csl-json)"
            )),
        }
    }
}

pub fn export(metas: &[Meta], format: Format) -> String {
    match format {
        Format::CslJson => {
            let items: Vec<Json> = metas.iter().map(csl_json).collect();
            serde_json::to_string_pretty(&items).expect("json") + "\n"
        }
        Format::Bibtex => metas.iter().map(bibtex).collect::<Vec<_>>().join("\n"),
    }
}

/// CSL-JSON: the meta.toml CSL fields, plus arXiv number/publisher for preprints.
pub fn csl_json(m: &Meta) -> Json {
    let mut v = m.to_csl_json();
    if let (Some(ax), Some(o)) = (&m.stacks.arxiv, v.as_object_mut()) {
        o.entry("number").or_insert(format!("arXiv:{ax}").into());
        if m.container_title.is_none() {
            o.entry("publisher").or_insert("arXiv".into());
        }
    }
    v
}

/// One BibTeX entry, with BibLaTeX field names where BibTeX has none (urldate, eprint).
pub fn bibtex(m: &Meta) -> String {
    let (ty, container_field) = match m.csl_type.as_str() {
        "article-journal" | "article-magazine" | "article-newspaper" | "review" => {
            ("article", Some("journal"))
        }
        "paper-conference" => ("inproceedings", Some("booktitle")),
        "chapter" | "entry-encyclopedia" | "entry-dictionary" => {
            ("incollection", Some("booktitle"))
        }
        "book" => ("book", None),
        "thesis" => ("phdthesis", None),
        "report" => ("techreport", None),
        _ => ("misc", None),
    };
    let csl = |k: &str| m.csl_str(k);
    let mut fields: Vec<(&str, Option<String>)> = vec![
        ("author", names(&m.author)),
        (
            "editor",
            names(&m.editor).filter(|_| matches!(ty, "book" | "incollection" | "inproceedings")),
        ),
        ("title", Some(protect_caps(&esc(&m.title)))),
    ];
    if let Some(f) = container_field {
        fields.push((f, m.container_title.as_deref().map(esc)));
    }
    let date = m.issued.as_ref().map(|d| d.parts()).unwrap_or_default();
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    // arXiv numbers are carried by eprint.
    let number = csl("issue")
        .or(csl("number"))
        .filter(|n| m.stacks.arxiv.is_none() || !n.to_lowercase().starts_with("arxiv:"));
    let publisher = match ty {
        "phdthesis" => ("school", csl("publisher")),
        "techreport" => ("institution", csl("publisher")),
        "misc" if m.container_title.is_some() && m.stacks.arxiv.is_none() => {
            ("howpublished", m.container_title.clone())
        }
        _ => ("publisher", csl("publisher")),
    };
    fields.extend([
        ("year", date.first().map(i64::to_string)),
        (
            "month",
            date.get(1)
                .and_then(|mo| MONTHS.get((*mo as usize).wrapping_sub(1)))
                .map(|s| s.to_string()),
        ),
        ("volume", csl("volume").as_deref().map(esc)),
        ("number", number.as_deref().map(esc)),
        (
            "pages",
            csl("page").map(|p| re!(r"\s*[-–—]+\s*").replace_all(&p, "--").into_owned()),
        ),
        (publisher.0, publisher.1.as_deref().map(esc)),
        ("doi", m.doi.clone()),
    ]);
    if let Some(ax) = &m.stacks.arxiv {
        fields.extend([
            ("eprint", Some(ax.clone())),
            ("archiveprefix", Some("arXiv".into())),
        ]);
    }
    fields.extend([
        ("url", m.url.clone()),
        ("urldate", m.csl_date("accessed").map(|d| d.iso())),
        ("isbn", csl("ISBN")),
        ("issn", csl("ISSN")),
        ("language", csl("language")),
    ]);

    let fields: Vec<(&str, String)> = fields
        .into_iter()
        .filter_map(|(k, v)| Some((k, v.filter(|v| !v.trim().is_empty())?)))
        .collect();
    let width = fields.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    let mut out = format!("@{ty}{{{},\n", m.key);
    for (k, v) in &fields {
        out += &format!("  {k:<width$} = {{{v}}},\n");
    }
    out + "}\n"
}

fn names(v: &[Name]) -> Option<String> {
    let names: Vec<String> = v
        .iter()
        .map(|n| match (&n.family, &n.given, &n.literal) {
            (Some(f), Some(g), _) => format!("{}, {}", esc(f), esc(g)),
            (Some(f), None, _) => esc(f),
            (None, _, Some(l)) => format!("{{{}}}", esc(l)),
            (None, g, None) => g.as_deref().map(esc).unwrap_or_default(),
        })
        .filter(|s| !s.is_empty())
        .collect();
    (!names.is_empty()).then(|| names.join(" and "))
}

/// Escape LaTeX specials; keep balanced braces, drop unbalanced closing ones.
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0;
    for c in s.chars() {
        match c {
            '\\' => out += "\\textbackslash{}",
            '&' | '%' | '$' | '#' | '_' => {
                out.push('\\');
                out.push(c);
            }
            '~' => out += "\\textasciitilde{}",
            '^' => out += "\\textasciicircum{}",
            '{' => {
                depth += 1;
                out.push(c);
            }
            '}' if depth > 0 => {
                depth -= 1;
                out.push(c);
            }
            '}' => {}
            c if c.is_whitespace() => out.push(' '),
            c => out.push(c),
        }
    }
    out + &"}".repeat(depth)
}

/// Brace words whose capitalization must survive bibliography styles (DNA, LaTeX, iPhone).
fn protect_caps(title: &str) -> String {
    let words = title.split(' ').map(|w| {
        if w.chars().skip(1).any(char::is_uppercase) && !w.contains('{') {
            format!("{{{w}}}")
        } else {
            w.into()
        }
    });
    words.collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::Date;

    #[test]
    fn bibtex_entry() {
        let mut m = Meta {
            key: "doe2015dna".into(),
            csl_type: "article-journal".into(),
            title: "DNA & the 50% rule: a $10 test".into(),
            author: vec![Name::parse("Doe, Jane"), Name::literal("The Consortium")],
            issued: Some(Date::new(vec![2015, 3])),
            container_title: Some("Journal of Things".into()),
            doi: Some("10.1/x".into()),
            ..Meta::default()
        };
        m.csl.insert("page".into(), "1-10".into());
        let b = bibtex(&m);
        assert!(b.starts_with("@article{doe2015dna,"), "{b}");
        assert!(b.contains("{DNA} \\& the 50\\% rule: a \\$10 test"), "{b}");
        assert!(b.contains("Doe, Jane and {The Consortium}"), "{b}");
        assert!(b.contains("month   = {mar}"), "{b}");
        assert!(b.contains("pages   = {1--10}"), "{b}");
    }

    #[test]
    fn escaping() {
        assert_eq!(esc("a}b{c"), "ab{c}");
        assert_eq!(esc("x_y"), "x\\_y");
    }
}
