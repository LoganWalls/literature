//! Heading outline of content.md, with byte ranges and approximate token counts.

use crate::util::collapse_ws;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use serde::Serialize;
use std::ops::Range;
use std::path::Path;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Section {
    /// 1-based position in the outline (`#5`); also the reader's heading id `s<ord>`.
    pub ord: usize,
    pub level: usize,
    /// Leading section number of the heading ("3.2"), if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<String>,
    pub heading: String,
    pub tokens: usize,
    /// Byte range in content.md: the heading up to the next heading of the same or a higher
    /// level.
    #[serde(skip)]
    pub span: Range<usize>,
}

/// The markdown parser for content.md and notes. The outline and the web reader both use it,
/// so they find the same headings and the reader's ids match the outline ordinals.
pub fn markdown(text: &str) -> Parser<'_> {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_MATH;
    Parser::new_ext(text, opts)
}

/// Rough token estimate (~4 bytes per token for English prose).
pub fn tokens(s: &str) -> usize {
    s.len().div_ceil(4)
}

/// Byte offset where the body starts, after the `+++` frontmatter block stacks writes.
pub fn body_start(text: &str) -> usize {
    let Some(i) = text.strip_prefix("+++\n").and_then(|r| r.find("\n+++")) else {
        return 0;
    };
    let rest = &text[i + 8..];
    text.len() - rest.trim_start_matches(['\n', '\r']).len()
}

pub fn outline(text: &str) -> Vec<Section> {
    // (start offset, level, heading) of every heading.
    let start = body_start(text);
    let mut raw: Vec<(usize, usize, String)> = Vec::new();
    let mut inside = false;
    for (ev, at) in markdown(&text[start..]).into_offset_iter() {
        match ev {
            Event::Start(Tag::Heading { level, .. }) => {
                raw.push((start + at.start, level as usize, String::new()));
                inside = true;
            }
            Event::End(TagEnd::Heading(_)) => inside = false,
            Event::Text(t) | Event::Code(t) if inside => raw.last_mut().unwrap().2 += &t,
            Event::InlineMath(t) if inside => raw.last_mut().unwrap().2 += &format!("${t}$"),
            Event::SoftBreak | Event::HardBreak if inside => raw.last_mut().unwrap().2 += " ",
            _ => {}
        }
    }

    // Converters like MinerU often emit every heading at one level. If all headings after the
    // first share a level, derive depth from the numbering instead ("3.2.1" → 3). The first
    // heading keeps its level as the title, unless it is numbered itself.
    let headings: Vec<String> = raw.iter().map(|r| collapse_ws(&r.2)).collect();
    let numbers: Vec<Option<String>> = headings.iter().map(|h| section_number(h)).collect();
    let flat = raw.len() > 2 && raw[1..].iter().all(|r| r.1 == raw[1].1);
    let min_level = raw.iter().map(|r| r.1).min().unwrap_or(1);
    let levels: Vec<usize> = (0..raw.len())
        .map(
            |i| match (flat && (i > 0 || numbers[i].is_some()), &numbers[i]) {
                (true, Some(n)) => min_level + n.split('.').count(),
                (true, None) => min_level + 1,
                (false, _) => raw[i].1,
            },
        )
        .collect();

    (0..raw.len())
        .map(|i| {
            let start = raw[i].0;
            let end = (i + 1..raw.len())
                .find(|&j| levels[j] <= levels[i])
                .map_or(text.len(), |j| raw[j].0);
            Section {
                ord: i + 1,
                level: levels[i],
                number: numbers[i].clone(),
                heading: headings[i].clone(),
                tokens: tokens(&text[start..end]),
                span: start..end,
            }
        })
        .collect()
}

/// Leading section number: "3.2 Method", "3.2. Method", "A.1 Proofs", "IV. Results".
pub fn section_number(heading: &str) -> Option<String> {
    let mut words = heading.split_whitespace();
    let first = words.next()?.trim_end_matches(['.', ':', ')']);
    words.next()?; // a lone number is a heading, not a numbered one
    let parts: Vec<&str> = first.split('.').collect();
    let roman = |p: &str| p.len() <= 5 && p.chars().all(|c| matches!(c, 'I' | 'V' | 'X'));
    let ok = parts.iter().enumerate().all(|(i, p)| {
        !p.is_empty()
            && (p.chars().all(|c| c.is_ascii_digit())
                || (i == 0 && roman(p))
                || (i == 0
                    && parts.len() > 1
                    && p.len() == 1
                    && p.chars().all(|c| c.is_ascii_uppercase())))
    });
    ok.then(|| first.to_string())
}

/// An image referenced from content.md.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Figure {
    /// Item-relative path (`images/fig3.png`).
    pub path: String,
    /// The image's alt text, or a "Figure N ..." line right after it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    /// Heading of the section the image is in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
}

/// Images whose longest side is below this many pixels are publisher badges ("Check for
/// updates", CrossMark, licence icons) rather than figures. The badges in PDF conversions are
/// 30-160 px; real figures are larger.
const MIN_FIGURE_PX: usize = 200;

/// Local images in content.md (an item folder `dir`), in document order (each path once),
/// skipping badge-sized ones. Images whose size cannot be read are kept.
pub fn figures(text: &str, dir: &Path) -> Vec<Figure> {
    let sections = outline(text);
    let mut out: Vec<Figure> = Vec::new();
    let caption_line = re!(r"(?i)^[*_>\s]*(fig(ure)?s?\.?|plate|scheme)\s*\d");
    for m in re!(r"!\[([^\]]*)\]\(\s*<?([^)\s>]+)>?[^)]*\)").captures_iter(text) {
        let path = m[2].trim_start_matches("./").to_string();
        if path.contains("://")
            || path.starts_with(['/', '#'])
            || out.iter().any(|f| f.path == path)
            || imagesize::size(dir.join(&path)).is_ok_and(|d| d.width.max(d.height) < MIN_FIGURE_PX)
        {
            continue;
        }
        let whole = m.get(0).unwrap();
        let after = text[whole.end()..]
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(2)
            .find(|l| caption_line.is_match(l));
        let alt = m[1].trim();
        let caption = after
            .or((alt.split_whitespace().count() > 2).then_some(alt))
            .map(|c| crate::util::head(c.trim_matches(['*', '_', '>', ' ']), 400).to_string());
        let section = sections
            .iter()
            .rev()
            .find(|s| s.span.start <= whole.start())
            .map(|s| s.heading.clone());
        out.push(Figure {
            path,
            caption,
            section,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PNG header claiming `w` x `h` pixels: enough for the size check.
    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        b.extend(w.to_be_bytes());
        b.extend(h.to_be_bytes());
        b.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
        b
    }

    #[test]
    fn figures_skip_badges() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("images")).unwrap();
        std::fs::write(dir.path().join("images/badge.png"), png(83, 83)).unwrap();
        std::fs::write(dir.path().join("images/fig1.png"), png(640, 180)).unwrap();
        let doc = "# T\n![](images/badge.png)\n\n![](images/missing.png)\n\n![](images/fig1.png)\n";
        let paths: Vec<String> = figures(doc, dir.path())
            .into_iter()
            .map(|f| f.path)
            .collect();
        assert_eq!(paths, ["images/missing.png", "images/fig1.png"]);
    }

    #[test]
    fn nested_sections() {
        let doc = "+++\nkey = \"x\"\n+++\n\n# Title\nintro\n## 1 Intro\naaa\n## 2 Method\nbbb\n### 2.1 Data\nccc\n## 3 Results\nddd\n";
        assert_eq!(&doc[body_start(doc)..body_start(doc) + 7], "# Title");
        let o = outline(doc);
        assert_eq!(o.len(), 5);
        assert_eq!(o[0].heading, "Title");
        assert_eq!(o[2].number.as_deref(), Some("2"));
        let method = &doc[o[2].span.clone()];
        assert!(method.contains("2.1 Data") && !method.contains("Results"));
    }

    #[test]
    fn flat_numbered_without_title() {
        let o = outline("# 1 Intro\na\n# 2 Method\nb\n# 3 Results\nc\n");
        assert!(o.iter().all(|s| s.level == 2), "{o:?}");
        assert_eq!(o[0].span, 0..12);
    }

    #[test]
    fn flat_headings_use_numbering() {
        let doc = "# Paper\n# 1. Intro\nx\n# 2. Method\ny\n# 2.1 Data\nz\n# 3. End\n";
        let o = outline(doc);
        let m = o.iter().find(|s| s.number.as_deref() == Some("2")).unwrap();
        let body = &doc[m.span.clone()];
        assert!(
            body.contains("2.1 Data") && !body.contains("3. End"),
            "{body}"
        );
    }

    /// Only what markdown reads as a heading counts: the web reader numbers the same ones.
    #[test]
    fn headings_as_markdown_reads_them() {
        let doc = "# A\n```\n# not heading\n```\n#hashtag\n\nUnderlined $x$\n---\n\n> ## Quoted\n\n<div>\n# raw html\n</div>\n";
        let o = outline(doc);
        let names: Vec<&str> = o.iter().map(|s| s.heading.as_str()).collect();
        assert_eq!(names, ["A", "Underlined $x$", "Quoted"]);
        assert_eq!(&doc[o[1].span.start..o[1].span.start + 10], "Underlined");
    }

    #[test]
    fn numbers() {
        assert_eq!(section_number("IV. Results").as_deref(), Some("IV"));
        assert_eq!(section_number("A.1 Proofs").as_deref(), Some("A.1"));
        assert_eq!(section_number("A Study"), None);
        assert_eq!(section_number("2"), None);
    }
}
