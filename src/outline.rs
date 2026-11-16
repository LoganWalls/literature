//! Heading outline of content.md, with byte ranges and approximate token counts.

use serde::Serialize;
use std::ops::Range;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Section {
    /// 1-based position in the outline (`#5`).
    pub ord: usize,
    pub level: usize,
    /// Leading section number of the heading ("3.2"), if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<String>,
    pub heading: String,
    pub tokens: usize,
    /// Byte range in content.md: the heading line up to the next heading of the same or a
    /// higher level.
    #[serde(skip)]
    pub span: Range<usize>,
}

/// Rough token estimate (~4 bytes per token for English prose).
pub fn tokens(s: &str) -> usize {
    s.len().div_ceil(4)
}

/// Byte offset where the body starts, after a `+++` (or `---`) frontmatter block.
pub fn body_start(text: &str) -> usize {
    for fence in ["+++", "---"] {
        let Some(rest) = text.strip_prefix(fence) else {
            continue;
        };
        if !rest.starts_with(['\n', '\r']) {
            continue;
        }
        if let Some(i) = rest.find(&format!("\n{fence}")) {
            let end = fence.len() + i + 1 + fence.len();
            return end + text[end..].len() - text[end..].trim_start_matches(['\n', '\r']).len();
        }
    }
    0
}

pub fn outline(text: &str) -> Vec<Section> {
    // (start offset, level, heading) of every ATX heading outside code fences and $$ blocks.
    let mut raw: Vec<(usize, usize, String)> = Vec::new();
    let (mut in_code, mut in_math) = (false, false);
    let mut pos = body_start(text);
    for line in text[pos..].split_inclusive('\n') {
        let t = line.trim_end();
        let tt = t.trim_start();
        if tt.starts_with("```") || tt.starts_with("~~~") {
            in_code = !in_code;
        } else if tt == "$$" {
            in_math = !in_math;
        } else if !in_code && !in_math {
            let hashes = t.len() - t.trim_start_matches('#').len();
            let rest = &t[hashes..];
            let heading = rest.trim().trim_end_matches('#').trim();
            if (1..=6).contains(&hashes) && rest.starts_with(' ') && !heading.is_empty() {
                raw.push((pos, hashes, heading.to_string()));
            }
        }
        pos += line.len();
    }

    // Converters like MinerU often emit every heading at one level. If all headings after the
    // first share a level, derive depth from the numbering instead ("3.2.1" → 3). The first
    // heading keeps its level as the title, unless it is numbered itself.
    let numbers: Vec<Option<String>> = raw.iter().map(|(_, _, h)| section_number(h)).collect();
    let flat = raw.len() > 2 && raw[1..].iter().all(|r| r.1 == raw[1].1);
    let min_level = raw.iter().map(|r| r.1).min().unwrap_or(1);
    let levels: Vec<usize> = raw
        .iter()
        .zip(&numbers)
        .enumerate()
        .map(
            |(i, ((_, level, _), num))| match (flat && (i > 0 || num.is_some()), num) {
                (true, Some(n)) => min_level + n.split('.').count(),
                (true, None) => min_level + 1,
                (false, _) => *level,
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
                heading: raw[i].2.clone(),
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

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn ignores_code_and_non_headings() {
        assert_eq!(outline("# A\n```\n# not heading\n```\n#hashtag\n").len(), 1);
    }

    #[test]
    fn numbers() {
        assert_eq!(section_number("IV. Results").as_deref(), Some("IV"));
        assert_eq!(section_number("A.1 Proofs").as_deref(), Some("A.1"));
        assert_eq!(section_number("A Study"), None);
        assert_eq!(section_number("2"), None);
    }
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

/// Local images in content.md, in document order (each path once).
pub fn figures(text: &str) -> Vec<Figure> {
    let sections = outline(text);
    let mut out: Vec<Figure> = Vec::new();
    let caption_line = re!(r"(?i)^[*_>\s]*(fig(ure)?s?\.?|plate|scheme)\s*\d");
    for m in re!(r"!\[([^\]]*)\]\(\s*<?([^)\s>]+)>?[^)]*\)").captures_iter(text) {
        let path = m[2].trim_start_matches("./").to_string();
        if path.contains("://")
            || path.starts_with(['/', '#'])
            || out.iter().any(|f| f.path == path)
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
