//! Exports: BibTeX and CSL-JSON, generated from `meta.toml`.

use crate::error::{Error, Result};
use crate::library::Library;
use crate::meta::{CslDate, Meta, Name};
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
            _ => Err(Error::invalid(format!(
                "unknown export format '{s}' (bibtex|csl-json)"
            ))),
        }
    }
}

/// Export items (in the order given).
pub fn export(lib: &Library, keys: &[String], fmt: Format) -> Result<String> {
    let metas: Vec<Meta> = keys.iter().map(|k| lib.load(k)).collect::<Result<_>>()?;
    Ok(match fmt {
        Format::CslJson => {
            let arr: Vec<Json> = metas.iter().map(csl_json).collect();
            serde_json::to_string_pretty(&arr)? + "\n"
        }
        Format::Bibtex => metas.iter().map(bibtex).collect::<Vec<_>>().join("\n"),
    })
}

/// CSL-JSON for one item: the meta.toml CSL fields plus a few derived ones.
pub fn csl_json(m: &Meta) -> Json {
    let mut v = m.to_csl_json();
    if let Json::Object(o) = &mut v {
        if let Some(ax) = &m.stacks.identifiers.arxiv {
            o.entry("number")
                .or_insert(Json::String(format!("arXiv:{ax}")));
            if m.container_title.is_none() {
                o.entry("publisher").or_insert(Json::String("arXiv".into()));
            }
        }
        // A published DOI recorded alongside an arXiv DOI is the one to cite.
        if let Some(d) = &m.stacks.identifiers.doi {
            o.insert("DOI".into(), Json::String(d.clone()));
        }
    }
    v
}

fn bib_type(m: &Meta) -> (&'static str, Option<&'static str>) {
    // (entry type, field that holds container-title)
    match m.csl_type.as_str() {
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
    }
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// Escape LaTeX specials; keep balanced braces, drop unbalanced ones.
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0i32;
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\textbackslash{}"),
            '&' | '%' | '$' | '#' | '_' => {
                out.push('\\');
                out.push(c);
            }
            '{' => {
                depth += 1;
                out.push(c)
            }
            '}' if depth > 0 => {
                depth -= 1;
                out.push(c)
            }
            '}' => {}
            '~' => out.push_str("\\textasciitilde{}"),
            '^' => out.push_str("\\textasciicircum{}"),
            c if c.is_whitespace() => out.push(' '),
            c => out.push(c),
        }
    }
    out.extend(std::iter::repeat_n('}', depth.max(0) as usize));
    out
}

/// Protect words whose capitalization must survive bibliography styles (DNA, LaTeX, iPhone).
fn protect_caps(title: &str) -> String {
    title
        .split(' ')
        .map(|w| {
            let rest_upper = w.chars().skip(1).any(|c| c.is_uppercase());
            if rest_upper && !w.contains('{') {
                format!("{{{w}}}")
            } else {
                w.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn bib_name(n: &Name) -> String {
    match (&n.family, &n.given, &n.literal) {
        (Some(f), Some(g), _) => format!("{}, {}", esc(f), esc(g)),
        (Some(f), None, _) => esc(f),
        (None, _, Some(l)) => format!("{{{}}}", esc(l)),
        (None, Some(g), None) => esc(g),
        _ => String::new(),
    }
}

fn names(v: &[Name]) -> Option<String> {
    let s: Vec<String> = v.iter().map(bib_name).filter(|s| !s.is_empty()).collect();
    (!s.is_empty()).then(|| s.join(" and "))
}

fn date_from_extra(m: &Meta, key: &str) -> Option<CslDate> {
    let v = m.extra.get(key)?;
    let json = serde_json::to_value(v).ok()?;
    serde_json::from_value(json).ok()
}

fn iso(d: &CslDate) -> Option<String> {
    let p = d.date_parts.first()?;
    Some(
        p.iter()
            .enumerate()
            .map(|(i, x)| {
                if i == 0 {
                    format!("{x:04}")
                } else {
                    format!("{x:02}")
                }
            })
            .collect::<Vec<_>>()
            .join("-"),
    )
}

/// One BibTeX entry (BibLaTeX-friendly field names where BibTeX has none: urldate, eprint).
pub fn bibtex(m: &Meta) -> String {
    let (ty, container_field) = bib_type(m);
    let mut f: Vec<(&str, String)> = Vec::new();
    let mut push = |k: &'static str, v: Option<String>| {
        if let Some(v) = v.filter(|v| !v.trim().is_empty()) {
            f.push((k, v));
        }
    };
    push("author", names(&m.author));
    if matches!(ty, "book" | "incollection" | "inproceedings") {
        push("editor", names(&m.editor));
    }
    push("title", Some(protect_caps(&esc(&m.title))));
    if let Some(field) = container_field {
        push(field, m.container_title.as_deref().map(esc));
    }
    if let Some(d) = &m.issued {
        let p = d.date_parts.first();
        push("year", p.and_then(|p| p.first()).map(|y| y.to_string()));
        push(
            "month",
            p.and_then(|p| p.get(1))
                .and_then(|mo| MONTHS.get((*mo as usize).wrapping_sub(1)))
                .map(|s| s.to_string()),
        );
    }
    push("volume", m.volume.as_deref().map(esc));
    let number = m.issue.clone().or(m.number.clone()).filter(|n| {
        // arXiv numbers are carried by eprint.
        !(m.stacks.identifiers.arxiv.is_some() && n.to_lowercase().starts_with("arxiv:"))
    });
    push("number", number.map(|s| esc(&s)));
    push(
        "pages",
        m.page
            .as_deref()
            .map(|p| p.replace(['-', '–'], "--").replace("----", "--")),
    );
    match ty {
        "phdthesis" => push("school", m.publisher.as_deref().map(esc)),
        "techreport" => push("institution", m.publisher.as_deref().map(esc)),
        "misc" if m.container_title.is_some() && m.stacks.identifiers.arxiv.is_none() => {
            push("howpublished", m.container_title.as_deref().map(esc))
        }
        _ => push("publisher", m.publisher.as_deref().map(esc)),
    }
    let doi = m.stacks.identifiers.doi.clone().or(m.doi.clone());
    push("doi", doi.clone());
    if let Some(ax) = &m.stacks.identifiers.arxiv {
        push("eprint", Some(ax.clone()));
        push("archiveprefix", Some("arXiv".into()));
    }
    push("url", m.url.clone());
    push(
        "urldate",
        date_from_extra(m, "accessed").as_ref().and_then(iso),
    );
    push("isbn", m.isbn.clone());
    push("issn", m.issn.clone());
    push("language", m.language.clone());

    let width = f.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    let mut out = format!("@{ty}{{{},\n", m.stacks.id);
    for (k, v) in &f {
        out.push_str(&format!("  {k:<width$} = {{{v}}},\n"));
    }
    out.push_str("}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::StacksMeta;

    #[test]
    fn bibtex_entry() {
        let m = Meta {
            csl_type: "article-journal".into(),
            title: "DNA & the 50% rule: a $10 test".into(),
            author: vec![
                Name::parse("Doe, Jane"),
                Name {
                    literal: Some("The Consortium".into()),
                    ..Default::default()
                },
            ],
            issued: Some(CslDate::from_ymd(vec![2015, 3])),
            container_title: Some("Journal of Things".into()),
            page: Some("1-10".into()),
            doi: Some("10.1/x".into()),
            stacks: StacksMeta {
                id: "doe2015dna".into(),
                ..Default::default()
            },
            ..Default::default()
        };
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
