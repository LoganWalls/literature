//! SQLite index: a disposable cache over the item folders, for search and dedup lookups.

use crate::error::Result;
use crate::ident::{arxiv_doi, norm_title, normalize_url};
use crate::meta::{Kind, Meta, Status};
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;

/// Bump when the schema changes: the index is then dropped and rebuilt from the folders.
const VERSION: i32 = 3;

const SCHEMA: &str = r#"
DROP TABLE IF EXISTS items; DROP TABLE IF EXISTS ids; DROP TABLE IF EXISTS tags;
DROP TABLE IF EXISTS fts;
CREATE TABLE items (
  id TEXT PRIMARY KEY, kind TEXT, title TEXT, norm_title TEXT, year INTEGER, authors TEXT,
  added TEXT, status TEXT, needs_review INTEGER,
  cover TEXT,            -- [stacks] cover, else the first figure in content.md
  cover_chosen INTEGER,  -- whether [stacks] cover is set
  venue TEXT, lede TEXT, -- container title; first sentence of the abstract
  stamp TEXT  -- mtimes of meta.toml, notes.md, content.md when indexed
);
CREATE INDEX items_norm_title ON items(norm_title);
CREATE INDEX items_status ON items(status);
-- identifiers for dedup and key lookup: doi, arxiv, pmid, isbn, url (web items), sha256 (stored files)
CREATE TABLE ids (item_id TEXT, scheme TEXT, value TEXT);
CREATE INDEX ids_value ON ids(scheme, value);
CREATE INDEX ids_item ON ids(item_id);
CREATE TABLE tags (item_id TEXT, tag TEXT);
CREATE INDEX tags_item ON tags(item_id);
CREATE INDEX tags_tag ON tags(tag);
CREATE VIRTUAL TABLE fts USING fts5(
  item_id UNINDEXED, title, authors, abstract, tags, notes, content,
  tokenize = 'porter unicode61'
);
"#;

pub struct Index {
    conn: Connection,
}

/// One search result / list row.
#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub key: String,
    pub title: String,
    pub authors: String,
    pub year: Option<i64>,
    pub kind: String,
    pub tags: Vec<String>,
    pub status: String,
    pub needs_review: bool,
    /// Item-relative path of the cover figure: the chosen one, else the first in content.md.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    #[serde(skip)]
    pub venue: Option<String>,
    #[serde(skip)]
    pub lede: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct Query {
    pub text: Option<String>,
    /// Pass `text` to FTS5 as-is instead of quoting each term.
    pub raw: bool,
    /// Items must have each tag or one of its children.
    pub tags: Vec<String>,
    pub not_tags: Vec<String>,
    pub kind: Option<Kind>,
    pub year_from: Option<i64>,
    pub year_to: Option<i64>,
    pub needs_review: bool,
    /// Only items without a chosen cover figure (`[stacks] cover`).
    pub no_cover: bool,
    /// Only papers with no stored file: waiting for their PDF.
    pub waiting: bool,
    /// Any of these conversion statuses.
    pub status: Vec<Status>,
    /// Strings put around matched terms in snippets (default `[` and `]`).
    pub marks: Option<(String, String)>,
    /// 0 = no limit.
    pub limit: usize,
}

/// `tags.tag` is the tag or one of its children (`status` matches `status/read`). The argument
/// must have no trailing `/`: see [`tag_arg`].
const HAS_TAG: &str =
    "EXISTS (SELECT 1 FROM tags t WHERE t.item_id = i.id AND instr(t.tag || '/', ? || '/') = 1)";

impl Index {
    pub fn open(path: &Path) -> Result<Index> {
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(15))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i32 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version != VERSION {
            tx.execute_batch(SCHEMA)?;
            tx.pragma_update(None, "user_version", VERSION)?;
        }
        tx.commit()?;
        Ok(Index { conn })
    }

    /// Freshness stamp of each indexed item.
    pub fn stamps(&self) -> Result<HashMap<String, String>> {
        let mut st = self.conn.prepare("SELECT id, stamp FROM items")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn keys(&self) -> Result<Vec<String>> {
        self.strings("SELECT id FROM items ORDER BY id", [])
    }

    pub fn clear(&self) -> Result<()> {
        self.conn.execute_batch(
            "DELETE FROM items; DELETE FROM ids; DELETE FROM tags; DELETE FROM fts;",
        )?;
        Ok(())
    }

    pub fn remove(&self, key: &str) -> Result<()> {
        for table in [
            "items WHERE id",
            "ids WHERE item_id",
            "tags WHERE item_id",
            "fts WHERE item_id",
        ] {
            self.conn
                .execute(&format!("DELETE FROM {table} = ?1"), [key])?;
        }
        Ok(())
    }

    /// (Re)index one item from its parsed folder contents.
    pub fn upsert(
        &self,
        m: &Meta,
        notes: Option<&str>,
        content: Option<&str>,
        stamp: &str,
    ) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        self.remove(&m.key)?;
        tx.execute(
            "INSERT INTO items(id, kind, title, norm_title, year, authors, added, status, needs_review, stamp,
                               cover, cover_chosen, venue, lede)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                m.key,
                m.stacks.kind.as_str(),
                m.title,
                norm_title(&m.title),
                m.year(),
                m.authors_short(),
                m.stacks.added,
                m.stacks.conversion.status.as_str(),
                m.stacks.needs_review,
                stamp,
                m.stacks.cover.clone().or_else(|| {
                    let first = crate::outline::figures(content?).into_iter().next()?;
                    Some(first.path)
                }),
                m.stacks.cover.is_some(),
                m.container_title,
                m.abstract_.as_deref().map(lede),
            ],
        )?;
        let mut ids: Vec<(&str, String)> = Vec::new();
        if let Some(d) = &m.doi {
            ids.push(("doi", d.to_lowercase()));
        }
        if let Some(a) = &m.stacks.arxiv {
            ids.push(("arxiv", a.clone()));
            ids.push(("doi", arxiv_doi(a)));
        }
        ids.extend(m.catalogue_ids());
        if m.stacks.kind != Kind::Paper {
            let urls = [m.url.as_deref(), m.stacks.source.as_deref()];
            ids.extend(
                urls.into_iter()
                    .flatten()
                    .filter_map(normalize_url)
                    .map(|u| ("url", u)),
            );
        }
        ids.extend(m.stacks.files.iter().map(|f| ("sha256", f.sha256.clone())));
        ids.sort();
        ids.dedup();
        for (scheme, value) in ids {
            tx.execute(
                "INSERT INTO ids VALUES (?1, ?2, ?3)",
                params![m.key, scheme, value],
            )?;
        }
        for t in &m.stacks.tags {
            tx.execute("INSERT INTO tags VALUES (?1, ?2)", params![m.key, t])?;
        }
        let authors: Vec<String> = m.author.iter().map(|a| a.display()).collect();
        tx.execute(
            "INSERT INTO fts VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                m.key,
                m.title,
                authors.join("; "),
                m.abstract_,
                m.stacks.tags.join(" "),
                notes,
                content.map(|c| &c[crate::outline::body_start(c)..]),
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The item with identifier `scheme:value`, if any.
    pub fn find(&self, scheme: &str, value: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT item_id FROM ids WHERE scheme = ?1 AND value = ?2 LIMIT 1",
                [scheme, value],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// An existing paper with this DOI or arXiv id, or (for titles of 3+ words) the same
    /// normalized title within a year (preprint and published versions are often a year apart).
    pub fn find_paper(
        &self,
        doi: Option<&str>,
        arxiv: Option<&str>,
        title: &str,
        year: Option<i64>,
    ) -> Result<Option<String>> {
        let probes = [
            ("doi", doi.map(str::to_lowercase)),
            ("arxiv", arxiv.map(str::to_string)),
        ];
        for (scheme, value) in probes {
            if let Some(hit) = value.map(|v| self.find(scheme, &v)).transpose()?.flatten() {
                return Ok(Some(hit));
            }
        }
        let nt = norm_title(title);
        if nt.split(' ').count() < 3 {
            return Ok(None);
        }
        let mut st = self
            .conn
            .prepare("SELECT id, year FROM items WHERE norm_title = ?1 AND kind = 'paper'")?;
        let rows: Vec<(String, Option<i64>)> = st
            .query_map([&nt], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows.into_iter().find_map(|(id, y)| match (y, year) {
            (Some(a), Some(b)) if (a - b).abs() > 1 => None,
            _ => Some(id),
        }))
    }

    /// Keys starting with `prefix` (at most `limit`).
    pub fn keys_with_prefix(&self, prefix: &str, limit: usize) -> Result<Vec<String>> {
        self.strings(
            "SELECT id FROM items WHERE substr(id, 1, length(?1)) = ?1 ORDER BY id LIMIT ?2",
            params![prefix, limit],
        )
    }

    /// How many items are queued for conversion or being converted.
    pub fn queued(&self) -> Result<usize> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM items WHERE status IN ('pending', 'running')",
            [],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// Keys with this conversion status, oldest first.
    pub fn with_status(&self, status: &str) -> Result<Vec<String>> {
        self.strings(
            "SELECT id FROM items WHERE status = ?1 ORDER BY added, id",
            [status],
        )
    }

    pub fn tag_counts(&self, prefix: Option<&str>) -> Result<Vec<(String, i64)>> {
        let mut st = self.conn.prepare(
            "SELECT tag, COUNT(*) FROM tags WHERE ?1 IS NULL OR instr(tag || '/', ?1 || '/') = 1
             GROUP BY tag ORDER BY tag",
        )?;
        let rows = st.query_map([prefix.map(tag_arg)], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn search(&self, q: &Query) -> Result<Vec<Hit>> {
        let mut sql = String::from(
            "SELECT i.id, i.title, i.authors, i.year, i.kind, i.status, i.needs_review,
               (SELECT group_concat(tag, ' ') FROM tags t WHERE t.item_id = i.id),
               i.cover, i.venue, i.lede",
        );
        let mut args: Vec<Value> = Vec::new();
        let text = q.text.as_deref().map(str::trim).filter(|t| !t.is_empty());
        match text {
            Some(t) => {
                // Columns: item_id, title, authors, abstract, tags, notes, content.
                sql += ", snippet(fts, -1, ?, ?, '…', 16), bm25(fts, 0, 10, 5, 3, 3, 2, 1) AS score
                         FROM fts JOIN items i ON i.id = fts.item_id WHERE fts MATCH ?";
                let (open, close) = q.marks.clone().unwrap_or(("[".into(), "]".into()));
                args.extend([open.into(), close.into()]);
                args.push(if q.raw { t.into() } else { fts_quote(t) }.into());
            }
            None => sql += ", NULL, NULL FROM items i WHERE 1",
        }
        for t in &q.tags {
            sql += &format!(" AND {HAS_TAG}");
            args.push(tag_arg(t).into());
        }
        for t in &q.not_tags {
            sql += &format!(" AND NOT {HAS_TAG}");
            args.push(tag_arg(t).into());
        }
        if let Some(k) = &q.kind {
            sql += " AND i.kind = ?";
            args.push(k.as_str().to_string().into());
        }
        if let Some(y) = q.year_from {
            sql += " AND i.year >= ?";
            args.push(y.into());
        }
        if let Some(y) = q.year_to {
            sql += " AND i.year <= ?";
            args.push(y.into());
        }
        if q.needs_review {
            sql += " AND i.needs_review";
        }
        if q.no_cover {
            sql += " AND NOT i.cover_chosen";
        }
        if q.waiting {
            sql += " AND i.kind = 'paper'
                     AND NOT EXISTS (SELECT 1 FROM ids f WHERE f.item_id = i.id AND f.scheme = 'sha256')";
        }
        if !q.status.is_empty() {
            sql += &format!(" AND i.status IN ({})", vec!["?"; q.status.len()].join(","));
            args.extend(q.status.iter().map(|s| s.as_str().to_string().into()));
        }
        sql += if text.is_some() {
            " ORDER BY score"
        } else {
            " ORDER BY i.added DESC, i.id"
        };
        if q.limit > 0 {
            sql += &format!(" LIMIT {}", q.limit);
        }
        let bad_query = |e: rusqlite::Error| match q.raw {
            true => err!(InvalidInput, "bad FTS5 query: {e}"),
            false => e.into(),
        };
        let mut st = self.conn.prepare(&sql)?;
        let rows = st
            .query_map(params_from_iter(args), |r| {
                Ok(Hit {
                    key: r.get(0)?,
                    title: r.get(1)?,
                    authors: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    year: r.get(3)?,
                    kind: r.get(4)?,
                    status: r.get(5)?,
                    needs_review: r.get(6)?,
                    tags: r
                        .get::<_, Option<String>>(7)?
                        .map(|t| t.split(' ').map(str::to_string).collect())
                        .unwrap_or_default(),
                    cover: r.get(8)?,
                    venue: r.get(9)?,
                    lede: r.get(10)?,
                    snippet: r.get(11)?,
                    score: r.get::<_, Option<f64>>(12)?.map(|s| -s),
                })
            })
            .map_err(bad_query)?;
        rows.collect::<rusqlite::Result<_>>().map_err(bad_query)
    }

    fn strings(&self, sql: &str, args: impl rusqlite::Params) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(sql)?;
        let rows = st.query_map(args, |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// The first sentence of an abstract, without markup, at most ~240 bytes.
fn lede(abstract_: &str) -> String {
    let text = crate::util::collapse_ws(&re!(r"<[^>]+>").replace_all(abstract_, " "));
    let text = text
        .trim_start_matches("Abstract")
        .trim_start_matches([':', '.', ' ']);
    let end = text
        .char_indices()
        .skip(40)
        .find(|&(i, c)| matches!(c, '.' | '?' | '!') && text[i + 1..].starts_with(' '))
        .map_or(text.len(), |(i, _)| i + 1);
    let first = &text[..end];
    match first.len() > 240 {
        true => format!("{}…", crate::util::head(first, 240).trim_end()),
        false => first.to_string(),
    }
}

/// A tag filter as typed: `project/` means the same as `project`.
fn tag_arg(t: &str) -> String {
    t.trim().trim_end_matches('/').to_string()
}

/// Quote each term so punctuation can't break FTS5 syntax; a trailing `*` stays a prefix query.
fn fts_quote(text: &str) -> String {
    text.split_whitespace()
        .map(|t| match t.strip_suffix('*').filter(|b| !b.is_empty()) {
            Some(body) => format!("\"{}\"*", body.replace('"', "\"\"")),
            None => format!("\"{}\"", t.replace('"', "\"\"")),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(fts_quote("loss aversion"), "\"loss\" \"aversion\"");
        assert_eq!(fts_quote("trans* \"x"), "\"trans\"* \"\"\"x\"");
    }
}
