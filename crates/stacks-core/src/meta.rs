//! `meta.toml`: CSL-JSON field names at the top level, app fields under `[stacks]`.

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

pub const META_FILE: &str = "meta.toml";

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Name {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub given: Option<String>,
    /// For organizations / single-field names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub literal: Option<String>,
}

impl Name {
    pub fn display(&self) -> String {
        match (&self.given, &self.family, &self.literal) {
            (Some(g), Some(f), _) => format!("{g} {f}"),
            (None, Some(f), _) => f.clone(),
            (_, None, Some(l)) => l.clone(),
            (Some(g), None, None) => g.clone(),
            _ => String::new(),
        }
    }
    pub fn family_or_literal(&self) -> Option<&str> {
        self.family.as_deref().or(self.literal.as_deref())
    }
    /// Parse "Family, Given" or "Given Family".
    pub fn parse(s: &str) -> Name {
        let s = s.trim();
        if let Some((f, g)) = s.split_once(',') {
            return Name {
                family: Some(f.trim().into()),
                given: nonempty(g.trim()),
                literal: None,
            };
        }
        match s.rsplit_once(' ') {
            Some((g, f)) => Name {
                family: Some(f.trim().into()),
                given: nonempty(g.trim()),
                literal: None,
            },
            None => Name {
                family: Some(s.into()),
                given: None,
                literal: None,
            },
        }
    }
}

fn nonempty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct CslDate {
    #[serde(rename = "date-parts", default, skip_serializing_if = "Vec::is_empty")]
    pub date_parts: Vec<Vec<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub literal: Option<String>,
}

impl CslDate {
    pub fn year(&self) -> Option<i64> {
        self.date_parts.first().and_then(|p| p.first()).copied()
    }
    pub fn from_ymd(parts: Vec<i64>) -> CslDate {
        CslDate {
            date_parts: vec![parts],
            literal: None,
        }
    }
    /// Parse "2017", "2017-06", "2017-06-12" (also accepts a full RFC3339 timestamp).
    pub fn parse(s: &str) -> Option<CslDate> {
        let s = s.trim();
        let date = s.split(['T', ' ']).next()?;
        let parts: Vec<i64> = date
            .split('-')
            .map(|p| p.parse().ok())
            .collect::<Option<_>>()?;
        if parts.is_empty() || parts.len() > 3 {
            return None;
        }
        Some(CslDate::from_ymd(parts))
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Paper,
    Web,
    Post,
    Other,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Paper => "paper",
            Kind::Web => "web",
            Kind::Post => "post",
            Kind::Other => "other",
        }
    }
    pub fn parse(s: &str) -> Result<Kind> {
        match s {
            "paper" => Ok(Kind::Paper),
            "web" => Ok(Kind::Web),
            "post" => Ok(Kind::Post),
            "other" => Ok(Kind::Other),
            _ => Err(Error::invalid(format!(
                "unknown kind '{s}' (paper|web|post|other)"
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Identifiers {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arxiv: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The main original (what `stacks path <key> original` returns).
    Primary,
    /// Additional versions (other arXiv versions, published PDF, ...).
    Version,
    /// Structured source used for conversion (e.g. arXiv HTML).
    Source,
    /// Anything else attached.
    Attachment,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Primary => "primary",
            Role::Version => "version",
            Role::Source => "source",
            Role::Attachment => "attachment",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileEntry {
    pub path: String,
    pub role: Role,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Where the file was fetched from (URL or original local path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ConvStatus {
    /// Nothing to convert (no original) or conversion disabled.
    #[default]
    None,
    Pending,
    Running,
    Done,
    Failed,
}

impl ConvStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ConvStatus::None => "none",
            ConvStatus::Pending => "pending",
            ConvStatus::Running => "running",
            ConvStatus::Done => "done",
            ConvStatus::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Conversion {
    #[serde(default)]
    pub status: ConvStatus,
    /// Which file produced content.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct StacksMeta {
    pub id: String,
    #[serde(default)]
    pub kind: Kind,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub added: String,
    /// What the item was added from (DOI, URL, file path...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// True when metadata was guessed and should be checked.
    #[serde(default)]
    pub needs_review: bool,
    #[serde(default)]
    pub identifiers: Identifiers,
    #[serde(default)]
    pub conversion: Conversion,
    #[serde(default)]
    pub files: Vec<FileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Meta {
    #[serde(rename = "type", default = "default_type")]
    pub csl_type: String,
    #[serde(default)]
    pub title: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "title-short"
    )]
    pub title_short: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub author: Vec<Name>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub editor: Vec<Name>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issued: Option<CslDate>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "container-title"
    )]
    pub container_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "DOI")]
    pub doi: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "URL")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "ISSN")]
    pub issn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "ISBN")]
    pub isbn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "abstract")]
    pub abstract_: Option<String>,
    /// Any other CSL fields the user adds by hand are preserved.
    #[serde(flatten)]
    pub extra: toml::Table,
    pub stacks: StacksMeta,
}

fn default_type() -> String {
    "article".into()
}

impl Meta {
    pub fn year(&self) -> Option<i64> {
        self.issued.as_ref().and_then(|d| d.year())
    }

    pub fn authors_short(&self) -> String {
        let fam: Vec<String> = self
            .author
            .iter()
            .map(|a| {
                a.family_or_literal()
                    .map(str::to_string)
                    .unwrap_or_else(|| a.display())
            })
            .collect();
        match fam.len() {
            0 => String::new(),
            1 => fam[0].clone(),
            2 => format!("{} & {}", fam[0], fam[1]),
            _ => format!("{} et al.", fam[0]),
        }
    }

    pub fn primary_file(&self) -> Option<&FileEntry> {
        self.stacks.files.iter().find(|f| f.role == Role::Primary)
    }

    pub fn source_file(&self) -> Option<&FileEntry> {
        self.stacks.files.iter().find(|f| f.role == Role::Source)
    }

    pub fn parse(text: &str) -> Result<Meta> {
        toml::from_str(text).map_err(|e| Error::invalid(format!("meta.toml: {e}")))
    }

    /// Serialize with readable formatting: one author per line, `[stacks]` tables last.
    pub fn to_toml(&self) -> Result<String> {
        use toml_edit::{ArrayOfTables, Item, Value};
        let mut doc = toml_edit::ser::to_document(self)
            .map_err(|e| Error::invalid(format!("serializing meta: {e}")))?;
        for key in ["author", "editor"] {
            if let Some(Item::Value(Value::Array(arr))) = doc.get_mut(key) {
                for v in arr.iter_mut() {
                    v.decor_mut().set_prefix("\n  ");
                }
                arr.set_trailing("\n");
                arr.set_trailing_comma(true);
            }
        }
        if let Some(item) = doc.get_mut("stacks") {
            if let Item::Value(Value::InlineTable(t)) = item {
                let mut table = std::mem::take(t).into_table();
                table.set_position(1000);
                for (i, k) in ["identifiers", "conversion"].iter().enumerate() {
                    if let Some(sub) = table.get_mut(k) {
                        if let Item::Value(Value::InlineTable(st)) = sub {
                            if st.is_empty() {
                                table.remove(k);
                                continue;
                            }
                            let mut st = std::mem::take(st).into_table();
                            st.set_position(1001 + i);
                            *sub = Item::Table(st);
                        }
                    }
                }
                if let Some(files) = table.get_mut("files") {
                    if let Item::Value(Value::Array(arr)) = files {
                        let mut aot = ArrayOfTables::new();
                        for v in arr.iter() {
                            if let Value::InlineTable(t) = v {
                                let mut t = t.clone().into_table();
                                t.set_position(1010);
                                aot.push(t);
                            }
                        }
                        *files = if aot.is_empty() {
                            Item::None
                        } else {
                            Item::ArrayOfTables(aot)
                        };
                    }
                }
                *item = Item::Table(table);
            }
        }
        Ok(doc.to_string())
    }

    /// Build CSL fields from a CSL-JSON object (doi.org content negotiation, etc.).
    /// Keeps a curated set of fields; unknown/bulky fields (references, licenses) are dropped.
    pub fn apply_csl_json(&mut self, v: &Json) {
        let s = |k: &str| -> Option<String> {
            match v.get(k)? {
                Json::String(s) => clean(s),
                Json::Array(a) => a.first().and_then(|x| x.as_str()).and_then(clean),
                Json::Number(n) => Some(n.to_string()),
                _ => None,
            }
        };
        if let Some(t) = s("type") {
            self.csl_type = map_csl_type(&t);
        }
        if let Some(t) = s("title") {
            self.title = collapse_ws(&t);
        }
        if let Some(t) = s("title-short").or_else(|| s("short-title")) {
            self.title_short = Some(t);
        }
        if let Some(a) = v.get("author").and_then(names_from_json) {
            self.author = a;
        }
        if let Some(a) = v.get("editor").and_then(names_from_json) {
            self.editor = a;
        }
        for key in [
            "issued",
            "published-print",
            "published-online",
            "published",
            "created",
        ] {
            if let Some(d) = v.get(key).and_then(date_from_json) {
                self.issued = Some(d);
                break;
            }
        }
        self.container_title = s("container-title").or(self.container_title.take());
        self.volume = s("volume").or(self.volume.take());
        self.issue = s("issue").or(self.issue.take());
        self.page = s("page").or(self.page.take());
        self.number = s("number").or(self.number.take());
        self.publisher = s("publisher").or(self.publisher.take());
        self.doi = s("DOI").map(|d| d.to_lowercase()).or(self.doi.take());
        self.url = s("URL").or(self.url.take());
        self.issn = s("ISSN").or(self.issn.take());
        self.isbn = s("ISBN").or(self.isbn.take());
        self.language = s("language").or(self.language.take());
        if let Some(a) = s("abstract") {
            self.abstract_ = Some(strip_tags(&a));
        }
    }

    /// CSL-JSON export of this item (for `show --json` / later `export`).
    pub fn to_csl_json(&self) -> Json {
        let mut v = serde_json::to_value(self).unwrap_or(Json::Null);
        if let Json::Object(m) = &mut v {
            m.remove("stacks");
            m.insert("id".into(), Json::String(self.stacks.id.clone()));
        }
        v
    }
}

fn names_from_json(v: &Json) -> Option<Vec<Name>> {
    let arr = v.as_array()?;
    let names: Vec<Name> = arr
        .iter()
        .filter_map(|a| {
            let g = a.get("given").and_then(|x| x.as_str()).and_then(clean);
            let f = a.get("family").and_then(|x| x.as_str()).and_then(clean);
            let l = a
                .get("literal")
                .or(a.get("name"))
                .and_then(|x| x.as_str())
                .and_then(clean);
            if g.is_none() && f.is_none() && l.is_none() {
                None
            } else if f.is_none() && l.is_none() {
                Some(Name::parse(g.as_deref().unwrap_or_default()))
            } else {
                Some(Name {
                    family: f,
                    given: g,
                    literal: l,
                })
            }
        })
        .collect();
    (!names.is_empty()).then_some(names)
}

fn date_from_json(v: &Json) -> Option<CslDate> {
    let parts = v.get("date-parts")?.as_array()?.first()?.as_array()?;
    let parts: Vec<i64> = parts
        .iter()
        .filter_map(|p| {
            p.as_i64()
                .or_else(|| p.as_str().and_then(|s| s.parse().ok()))
        })
        .collect();
    (!parts.is_empty()).then(|| CslDate::from_ymd(parts))
}

fn clean(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

pub fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Strip XML/HTML tags (Crossref abstracts are JATS) and tidy whitespace.
pub fn strip_tags(s: &str) -> String {
    let re = regex::Regex::new(r"<[^>]+>").unwrap();
    let text = re.replace_all(s, " ");
    let text = text
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    let text = collapse_ws(&text);
    text.strip_prefix("Abstract ")
        .map(str::to_string)
        .unwrap_or(text)
}

/// Map Crossref/DataCite type names onto CSL types.
pub fn map_csl_type(t: &str) -> String {
    match t {
        "journal-article" => "article-journal",
        "proceedings-article" => "paper-conference",
        "book-chapter" => "chapter",
        "posted-content" | "preprint" => "article",
        "monograph" | "edited-book" | "reference-book" => "book",
        "dissertation" => "thesis",
        "report-component" => "report",
        "dataset" => "dataset",
        other => other,
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Meta {
        Meta {
            csl_type: "article-journal".into(),
            title: "Attention Is All You Need".into(),
            author: vec![Name::parse("Vaswani, Ashish"), Name::parse("Noam Shazeer")],
            issued: Some(CslDate::from_ymd(vec![2017, 6, 12])),
            doi: Some("10.48550/arxiv.1706.03762".into()),
            abstract_: Some("Line one.\nLine two.".into()),
            stacks: StacksMeta {
                id: "vaswani2017attention".into(),
                tags: vec!["status/to-read".into()],
                added: "2026-11-15T10:12:00Z".into(),
                files: vec![FileEntry {
                    path: "original.pdf".into(),
                    role: Role::Primary,
                    sha256: "abc".into(),
                    label: None,
                    source: None,
                    added: None,
                }],
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn roundtrip() {
        let m = sample();
        let s = m.to_toml().unwrap();
        assert!(
            s.find("title =").unwrap() < s.find("[stacks]").unwrap(),
            "{s}"
        );
        assert!(s.contains("[[stacks.files]]"), "{s}");
        println!("{s}");
        let back = Meta::parse(&s).unwrap();
        assert_eq!(back, m, "{s}");
    }

    #[test]
    fn extra_fields_preserved() {
        let mut m = sample();
        m.extra
            .insert("note".into(), toml::Value::String("hello".into()));
        let s = m.to_toml().unwrap();
        let back = Meta::parse(&s).unwrap();
        assert_eq!(
            back.extra.get("note").and_then(|v| v.as_str()),
            Some("hello")
        );
    }

    #[test]
    fn name_parse() {
        assert_eq!(
            Name::parse("Kahneman, Daniel").family.as_deref(),
            Some("Kahneman")
        );
        assert_eq!(
            Name::parse("Daniel Kahneman").family.as_deref(),
            Some("Kahneman")
        );
    }
}
