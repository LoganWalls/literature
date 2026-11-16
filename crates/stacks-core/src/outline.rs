//! Heading outline of content.md, with byte ranges and approximate token counts.

use serde::Serialize;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Section {
    /// 1-based position in the outline.
    pub ord: usize,
    pub level: u8,
    /// Leading section number from the heading ("3.2"), if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<String>,
    pub heading: String,
    /// Byte offsets into content.md: heading line start .. start of the next heading of same or higher level.
    pub start: usize,
    pub end: usize,
    pub tokens: usize,
}

/// Rough token estimate (~4 chars/token for English prose).
pub fn estimate_tokens(s: &str) -> usize {
    s.len().div_ceil(4)
}

/// Byte offset where the body starts (after a `+++`/`---` frontmatter block).
pub fn body_start(text: &str) -> usize {
    for fence in ["+++", "---"] {
        if let Some(rest) = text.strip_prefix(fence) {
            if rest.starts_with('\n') || rest.starts_with("\r\n") {
                let needle = format!("\n{fence}");
                if let Some(i) = rest.find(&needle) {
                    let mut end = fence.len() + i + needle.len();
                    while text[end..].starts_with(['\n', '\r']) {
                        end += 1;
                    }
                    return end;
                }
            }
        }
    }
    0
}

pub fn outline(text: &str) -> Vec<Section> {
    let base = body_start(text);
    let mut raw: Vec<(usize, u8, String)> = Vec::new();
    let mut in_fence = false;
    let mut in_math = false;
    let mut pos = base;
    for line in text[base..].split_inclusive('\n') {
        let t = line.trim_end();
        let tt = t.trim_start();
        if tt.starts_with("```") || tt.starts_with("~~~") {
            in_fence = !in_fence;
        } else if tt == "$$" {
            in_math = !in_math;
        } else if !in_fence && !in_math && t.starts_with('#') {
            let hashes = t.chars().take_while(|c| *c == '#').count();
            if (1..=6).contains(&hashes) {
                let rest = &t[hashes..];
                if rest.starts_with(' ') || rest.is_empty() {
                    let heading = rest.trim().trim_end_matches('#').trim().to_string();
                    if !heading.is_empty() {
                        raw.push((pos, hashes as u8, heading));
                    }
                }
            }
        }
        pos += line.len();
    }

    // Converters like MinerU often emit every heading at the same level. If headings are
    // flat, derive depth from section numbering ("3.2.1" -> 3).
    let numbers: Vec<Option<String>> = raw.iter().map(|(_, _, h)| section_number(h)).collect();
    let flat = raw.len() > 2 && {
        let lv: std::collections::BTreeSet<u8> = raw.iter().skip(1).map(|r| r.1).collect();
        lv.len() == 1
    };
    let min_level = raw.iter().map(|r| r.1).min().unwrap_or(1);
    let levels: Vec<u8> = raw
        .iter()
        .zip(&numbers)
        .enumerate()
        .map(|(i, ((_, lvl, _), num))| {
            if flat && i > 0 {
                // keep the title (first heading) at the top; others by numbering
                let depth = num
                    .as_ref()
                    .map(|n| n.split('.').count() as u8)
                    .unwrap_or(1);
                min_level + depth
            } else {
                *lvl
            }
        })
        .collect();

    let mut out = Vec::with_capacity(raw.len());
    for i in 0..raw.len() {
        let (start, _, ref heading) = raw[i];
        let level = levels[i];
        let end = (i + 1..raw.len())
            .find(|&j| levels[j] <= level)
            .map(|j| raw[j].0)
            .unwrap_or(text.len());
        out.push(Section {
            ord: i + 1,
            level,
            number: numbers[i].clone(),
            heading: heading.clone(),
            start,
            end,
            tokens: estimate_tokens(&text[start..end]),
        });
    }
    out
}

/// Extract a leading section number: "3.2 Method", "3.2. Method", "A.1 Proofs", "IV. Results".
pub fn section_number(heading: &str) -> Option<String> {
    let first = heading.split_whitespace().next()?;
    let cand = first.trim_end_matches(['.', ':', ')']);
    if cand.is_empty() {
        return None;
    }
    let parts: Vec<&str> = cand.split('.').collect();
    let ok = parts.iter().enumerate().all(|(i, p)| {
        !p.is_empty()
            && (p.chars().all(|c| c.is_ascii_digit())
                || (i == 0
                    && p.len() == 1
                    && p.chars().all(|c| c.is_ascii_uppercase())
                    && parts.len() > 1)
                || (i == 0 && is_roman(p)))
    });
    (ok && heading.split_whitespace().count() > 1).then(|| cand.to_string())
}

fn is_roman(s: &str) -> bool {
    !s.is_empty() && s.len() <= 5 && s.chars().all(|c| matches!(c, 'I' | 'V' | 'X'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_sections() {
        let doc = "+++\nid = \"x\"\n+++\n\n# Title\nintro\n## 1 Intro\naaa\n## 2 Method\nbbb\n### 2.1 Data\nccc\n## 3 Results\nddd\n";
        let o = outline(doc);
        assert_eq!(o.len(), 5);
        assert_eq!(o[0].heading, "Title");
        assert_eq!(o[2].number.as_deref(), Some("2"));
        let method = &doc[o[2].start..o[2].end];
        assert!(method.contains("2.1 Data") && !method.contains("Results"));
    }

    #[test]
    fn flat_headings_use_numbering() {
        let doc = "# Paper\n# 1. Intro\nx\n# 2. Method\ny\n# 2.1 Data\nz\n# 3. End\n";
        let o = outline(doc);
        let m = o.iter().find(|s| s.number.as_deref() == Some("2")).unwrap();
        let body = &doc[m.start..m.end];
        assert!(
            body.contains("2.1 Data") && !body.contains("3. End"),
            "{body}"
        );
    }

    #[test]
    fn ignores_code() {
        let o = outline("# A\n```\n# not heading\n```\n");
        assert_eq!(o.len(), 1);
    }
}
