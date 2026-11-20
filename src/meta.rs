//! `meta.toml`: CSL-JSON fields at the top level, app fields under `[stacks]`.
//!
//! Only the CSL fields the code reasons about are typed; any other CSL field (volume, page,
//! publisher, accessed, ...) lives in `csl` and round-trips unchanged.

use crate::error::Result;
use crate::util::collapse_ws;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    /// The citekey: the item's folder name. Not stored in the file.
    #[serde(skip)]
    pub key: String,
    #[serde(rename = "type", default = "default_type")]
    pub csl_type: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub author: Vec<Name>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub editor: Vec<Name>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issued: Option<Date>,
    #[serde(
        default,
        rename = "container-title",
        skip_serializing_if = "Option::is_none"
    )]
    pub container_title: Option<String>,
    /// The DOI to cite: the published version's when known, else e.g. arXiv's.
    #[serde(default, rename = "DOI", skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    #[serde(default, rename = "URL", skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, rename = "abstract", skip_serializing_if = "Option::is_none")]
    pub abstract_: Option<String>,
    /// Every other CSL field.
    #[serde(flatten)]
    pub csl: toml::Table,
    #[serde(default)]
    pub stacks: Stacks,
}

fn default_type() -> String {
    "article".into()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Stacks {
    #[serde(default)]
    pub kind: Kind,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub added: String,
    /// What was passed to `add` (DOI, URL, file path, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arxiv: Option<String>,
    /// True when the metadata was guessed and should be checked.
    #[serde(default)]
    pub needs_review: bool,
    /// Item-relative path of the figure that best shows the item's central idea or finding;
    /// the web UI uses it as the item's cover. Unset: the first figure in content.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    #[serde(default)]
    pub conversion: Conversion,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileEntry>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Paper,
    Web,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Paper => "paper",
            Kind::Web => "web",
        }
    }

    pub fn parse(s: &str) -> Result<Kind> {
        match s {
            "paper" => Ok(Kind::Paper),
            "web" => Ok(Kind::Web),
            _ => Err(err!(InvalidInput, "unknown kind '{s}' (paper|web)")),
        }
    }
}

/// Conversion state. `pending` items are the work queue; the worker drains it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Nothing to convert, or conversion not requested.
    #[default]
    None,
    Pending,
    Running,
    Done,
    Failed,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::None => "none",
            Status::Pending => "pending",
            Status::Running => "running",
            Status::Done => "done",
            Status::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Conversion {
    #[serde(default)]
    pub status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converter: Option<String>,
    /// Item-relative path of the file that produced content.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// Last failure (tail of the converter log).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The main original (`original.pdf` / `original.html`).
    Primary,
    /// Other versions (another arXiv version, the published PDF, a newer snapshot).
    Version,
    /// A structured source preferred for conversion (arXiv HTML).
    Source,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub role: Role,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Where the file came from (URL or local path); also the base URL for relative links.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Name {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub given: Option<String>,
    /// Organizations, handles and other single-field names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub literal: Option<String>,
}

impl Name {
    /// Parse "Family, Given" or "Given Family".
    pub fn parse(s: &str) -> Name {
        let s = s.trim();
        let (family, given) = match s.split_once(',') {
            Some((f, g)) => (f, g),
            None => match s.rsplit_once(' ') {
                Some((g, f)) => (f, g),
                None => (s, ""),
            },
        };
        let given = given.trim();
        Name {
            family: Some(family.trim().into()),
            given: (!given.is_empty()).then(|| given.into()),
            literal: None,
        }
    }

    pub fn literal(s: &str) -> Name {
        Name {
            literal: Some(s.into()),
            ..Name::default()
        }
    }

    /// "Given Family", or whichever part exists.
    pub fn display(&self) -> String {
        match (&self.given, &self.family) {
            (Some(g), Some(f)) => format!("{g} {f}"),
            (None, Some(f)) => f.clone(),
            _ => self
                .literal
                .clone()
                .or(self.given.clone())
                .unwrap_or_default(),
        }
    }

    /// Family name, else the literal name, else the display name.
    pub fn short(&self) -> String {
        self.family
            .clone()
            .or(self.literal.clone())
            .unwrap_or_else(|| self.display())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Date {
    #[serde(rename = "date-parts", default, skip_serializing_if = "Vec::is_empty")]
    pub date_parts: Vec<Vec<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub literal: Option<String>,
}

impl Date {
    pub fn new(parts: Vec<i64>) -> Date {
        Date {
            date_parts: vec![parts],
            literal: None,
        }
    }

    pub fn today() -> Date {
        use chrono::Datelike;
        let d = chrono::Utc::now().date_naive();
        Date::new(vec![d.year().into(), d.month().into(), d.day().into()])
    }

    pub fn parts(&self) -> &[i64] {
        self.date_parts.first().map_or(&[], Vec::as_slice)
    }

    pub fn year(&self) -> Option<i64> {
        self.parts().first().copied()
    }

    /// Parse "2017", "2017-06", "2017-06-12", or the date part of a timestamp.
    pub fn parse(s: &str) -> Option<Date> {
        let date = s.trim().split(['T', ' ']).next()?;
        let parts: Vec<i64> = date
            .split('-')
            .map(|p| p.parse().ok())
            .collect::<Option<_>>()?;
        (1..=3).contains(&parts.len()).then(|| Date::new(parts))
    }

    /// "2017-06-12" (zero padded).
    pub fn iso(&self) -> String {
        self.parts()
            .iter()
            .enumerate()
            .map(|(i, x)| {
                if i == 0 {
                    format!("{x:04}")
                } else {
                    format!("{x:02}")
                }
            })
            .collect::<Vec<_>>()
            .join("-")
    }
}

/// CSL fields copied verbatim from CSL-JSON (doi.org / Crossref) besides the typed ones.
const CSL_EXTRA: &[&str] = &[
    "title-short",
    "volume",
    "issue",
    "page",
    "number",
    "publisher",
    "ISSN",
    "ISBN",
    "PMID",
    "PMCID",
    "edition",
    "publisher-place",
    "number-of-pages",
    "collection-title",
    "language",
];

impl Meta {
    pub fn parse(text: &str) -> Result<Meta> {
        toml::from_str(text).map_err(|e| err!(InvalidInput, "meta.toml: {e}"))
    }

    pub fn year(&self) -> Option<i64> {
        self.issued.as_ref().and_then(Date::year)
    }

    pub fn primary(&self) -> Option<&FileEntry> {
        self.stacks.files.iter().find(|f| f.role == Role::Primary)
    }

    pub fn has_source(&self) -> bool {
        self.stacks.files.iter().any(|f| f.role == Role::Source)
    }

    /// "Smith", "Smith & Doe", "Smith et al.".
    pub fn authors_short(&self) -> String {
        let a: Vec<String> = self.author.iter().map(Name::short).collect();
        match a.as_slice() {
            [] => String::new(),
            [one] => one.clone(),
            [x, y] => format!("{x} & {y}"),
            [x, ..] => format!("{x} et al."),
        }
    }

    /// An untyped CSL field as a string (numbers are stringified).
    pub fn csl_str(&self, key: &str) -> Option<String> {
        match self.csl.get(key)? {
            toml::Value::String(s) => Some(s.clone()),
            toml::Value::Integer(i) => Some(i.to_string()),
            _ => None,
        }
    }

    /// PubMed id and ISBNs (as ISBN-13): identifiers besides the DOI and arXiv id that mark
    /// the same paper or book.
    pub fn catalogue_ids(&self) -> Vec<(&'static str, String)> {
        let pmid = self.csl_str("PMID").map(|p| ("pmid", p));
        let isbns = (self.csl_str("ISBN").as_deref())
            .map(crate::ident::isbns_in)
            .unwrap_or_default();
        pmid.into_iter()
            .chain(isbns.into_iter().map(|i| ("isbn", i)))
            .collect()
    }

    /// A date stored in an untyped CSL field (e.g. `accessed`).
    pub fn csl_date(&self, key: &str) -> Option<Date> {
        self.csl.get(key)?.clone().try_into().ok()
    }

    /// Fill CSL fields from a CSL-JSON object (doi.org content negotiation, Crossref).
    /// Fields missing from `v` are left alone; bulky ones (references, licenses) are ignored.
    pub fn apply_csl_json(&mut self, v: &Json) {
        let s = |k: &str| json_str(v.get(k)?);
        if let Some(t) = s("type") {
            self.csl_type = csl_type(&t).into();
        }
        if let Some(t) = s("title") {
            self.title = collapse_ws(&t);
        }
        if let Some(a) = v.get("author").and_then(json_names) {
            self.author = a;
        }
        if let Some(a) = v.get("editor").and_then(json_names) {
            self.editor = a;
        }
        let dates = [
            "issued",
            "published-print",
            "published-online",
            "published",
            "created",
        ];
        if let Some(d) = dates.iter().find_map(|k| json_date(v.get(*k)?)) {
            self.issued = Some(d);
        }
        if let Some(c) = s("container-title") {
            self.container_title = Some(c);
        }
        if let Some(d) = s("DOI") {
            self.doi = Some(d.to_lowercase());
        }
        if let Some(u) = s("URL") {
            self.url = Some(u);
        }
        if let Some(a) = s("abstract") {
            self.abstract_ = Some(strip_tags(&a));
        }
        for k in CSL_EXTRA {
            let value = s(k).or_else(|| (*k == "title-short").then(|| s("short-title")).flatten());
            if let Some(x) = value {
                self.csl.insert(k.to_string(), x.into());
            }
        }
    }

    /// CSL-JSON for this item (`id` = citekey).
    pub fn to_csl_json(&self) -> Json {
        // TOML datetimes (hand-written fields) would serialize as a private wrapper object.
        fn plain(v: &mut toml::Value) {
            match v {
                toml::Value::Datetime(d) => *v = d.to_string().into(),
                toml::Value::Array(a) => a.iter_mut().for_each(plain),
                toml::Value::Table(t) => t.iter_mut().for_each(|(_, v)| plain(v)),
                _ => {}
            }
        }
        let mut m = self.clone();
        m.csl.iter_mut().for_each(|(_, v)| plain(v));
        let mut v = serde_json::to_value(&m).expect("meta serializes");
        let o = v.as_object_mut().expect("meta is an object");
        o.remove("stacks");
        o.insert("id".into(), self.key.clone().into());
        v
    }

    /// Readable TOML: one author per line, `[stacks]` tables at the end.
    pub fn to_toml(&self) -> String {
        use toml_edit::Item;
        let mut doc = toml_edit::ser::to_document(self).expect("meta serializes");
        for key in ["author", "editor"] {
            if let Some(arr) = doc.get_mut(key).and_then(Item::as_array_mut) {
                arr.iter_mut().for_each(|v| {
                    v.decor_mut().set_prefix("\n  ");
                });
                arr.set_trailing("\n");
                arr.set_trailing_comma(true);
            }
        }
        if let Some(Ok(mut stacks)) = doc.remove("stacks").map(Item::into_table) {
            if let Some(Ok(t)) = stacks.remove("conversion").map(Item::into_table) {
                stacks.insert("conversion", Item::Table(t));
            }
            if let Some(Ok(files)) = stacks.remove("files").map(Item::into_array_of_tables) {
                stacks.insert("files", Item::ArrayOfTables(files));
            }
            doc.insert("stacks", Item::Table(stacks));
        }
        doc.to_string()
    }
}

fn json_str(v: &Json) -> Option<String> {
    let s = match v {
        Json::String(s) => s.trim().to_string(),
        Json::Array(a) => return a.first().and_then(json_str),
        Json::Number(n) => n.to_string(),
        _ => return None,
    };
    (!s.is_empty()).then_some(s)
}

fn json_names(v: &Json) -> Option<Vec<Name>> {
    let names: Vec<Name> = v
        .as_array()?
        .iter()
        .filter_map(|a| {
            let get = |k: &str| a.get(k).and_then(json_str);
            let n = Name {
                family: get("family"),
                given: get("given"),
                literal: get("literal").or_else(|| get("name")),
            };
            match (&n.family, &n.literal, &n.given) {
                (None, None, None) => None,
                (None, None, Some(g)) => Some(Name::parse(g)),
                _ => Some(n),
            }
        })
        .collect();
    (!names.is_empty()).then_some(names)
}

fn json_date(v: &Json) -> Option<Date> {
    let parts: Vec<i64> = v
        .pointer("/date-parts/0")?
        .as_array()?
        .iter()
        .filter_map(|p| p.as_i64().or_else(|| p.as_str()?.parse().ok()))
        .collect();
    (!parts.is_empty()).then(|| Date::new(parts))
}

/// Strip XML/HTML tags (Crossref abstracts are JATS) and tidy whitespace.
pub fn strip_tags(s: &str) -> String {
    let text = re!(r"<[^>]+>").replace_all(s, " ");
    let text = collapse_ws(
        &text
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&"),
    );
    match text.strip_prefix("Abstract ") {
        Some(t) => t.into(),
        None => text,
    }
}

/// Map Crossref/DataCite type names onto CSL types.
fn csl_type(t: &str) -> &str {
    match t {
        "journal-article" => "article-journal",
        "proceedings-article" => "paper-conference",
        "book-chapter" => "chapter",
        "posted-content" | "preprint" => "article",
        "monograph" | "edited-book" | "reference-book" => "book",
        "dissertation" => "thesis",
        "report-component" => "report",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Meta {
        let mut m = Meta {
            csl_type: "article-journal".into(),
            title: "Attention Is All You Need".into(),
            author: vec![Name::parse("Vaswani, Ashish"), Name::parse("Noam Shazeer")],
            issued: Some(Date::new(vec![2017, 6, 12])),
            doi: Some("10.48550/arxiv.1706.03762".into()),
            abstract_: Some("Line one.\nLine two.".into()),
            stacks: Stacks {
                tags: vec!["status/to-read".into()],
                added: "2026-11-15T10:12:00Z".into(),
                files: vec![FileEntry {
                    path: "original.pdf".into(),
                    role: Role::Primary,
                    sha256: "abc".into(),
                    label: None,
                    source: None,
                }],
                ..Stacks::default()
            },
            ..Meta::default()
        };
        m.csl.insert("volume".into(), "30".into());
        m.csl.insert(
            "accessed".into(),
            toml::Value::try_from(Date::today()).unwrap(),
        );
        m
    }

    #[test]
    fn roundtrip() {
        let m = sample();
        let s = m.to_toml();
        assert!(
            s.find("volume").unwrap() < s.find("[stacks]").unwrap(),
            "{s}"
        );
        assert!(
            s.find("[stacks]").unwrap() < s.find("[stacks.conversion]").unwrap(),
            "{s}"
        );
        assert!(s.contains("[[stacks.files]]"), "{s}");
        assert!(s.contains("author = [\n  {"), "{s}");
        assert_eq!(Meta::parse(&s).unwrap(), m, "{s}");
        assert_eq!(m.csl_date("accessed"), Some(Date::today()));
        assert_eq!(m.csl_str("volume").as_deref(), Some("30"));
    }

    #[test]
    fn csl_json() {
        let mut m = Meta::default();
        m.apply_csl_json(&serde_json::json!({
            "type": "journal-article", "title": ["A  Title"], "volume": 7, "DOI": "10.1/ABC",
            "author": [{"family": "Doe", "given": "Jane"}, {"name": "The Group"}],
            "published-print": {"date-parts": [[2015, 3]]}, "short-title": ["Short"],
        }));
        assert_eq!(m.csl_type, "article-journal");
        assert_eq!(m.title, "A Title");
        assert_eq!(m.year(), Some(2015));
        assert_eq!(m.doi.as_deref(), Some("10.1/abc"));
        assert_eq!(m.author[1].literal.as_deref(), Some("The Group"));
        assert_eq!(m.csl_str("volume").as_deref(), Some("7"));
        assert_eq!(m.csl_str("title-short").as_deref(), Some("Short"));
    }

    #[test]
    fn names() {
        assert_eq!(
            Name::parse("Kahneman, Daniel").family.as_deref(),
            Some("Kahneman")
        );
        assert_eq!(
            Name::parse("Daniel Kahneman").given.as_deref(),
            Some("Daniel")
        );
        assert_eq!(Name::parse("Plato").display(), "Plato");
    }
}
