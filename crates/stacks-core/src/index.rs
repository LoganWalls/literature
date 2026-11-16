//! SQLite index: a rebuildable cache over the item folders (plus the job queue).

use crate::error::{Error, Result};
use crate::meta::Meta;
use crate::outline::Section;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::path::Path;

const SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT);
CREATE TABLE IF NOT EXISTS items (
  id TEXT PRIMARY KEY,
  kind TEXT, type TEXT, title TEXT, norm_title TEXT, year INTEGER, container TEXT,
  doi TEXT, arxiv TEXT, url TEXT, added TEXT,
  conversion_status TEXT, needs_review INTEGER,
  authors TEXT, content_tokens INTEGER,
  meta_mtime INTEGER, notes_mtime INTEGER, content_mtime INTEGER
);
CREATE INDEX IF NOT EXISTS items_doi ON items(doi);
CREATE INDEX IF NOT EXISTS items_arxiv ON items(arxiv);
CREATE INDEX IF NOT EXISTS items_norm_title ON items(norm_title);
CREATE TABLE IF NOT EXISTS ids (item_id TEXT, scheme TEXT, value TEXT);
CREATE INDEX IF NOT EXISTS ids_value ON ids(scheme, value);
CREATE TABLE IF NOT EXISTS authors (item_id TEXT, pos INTEGER, family TEXT, given TEXT);
CREATE INDEX IF NOT EXISTS authors_item ON authors(item_id);
CREATE TABLE IF NOT EXISTS tags (item_id TEXT, tag TEXT);
CREATE INDEX IF NOT EXISTS tags_tag ON tags(tag);
CREATE INDEX IF NOT EXISTS tags_item ON tags(item_id);
CREATE TABLE IF NOT EXISTS files (item_id TEXT, path TEXT, role TEXT, sha256 TEXT, label TEXT, source TEXT);
CREATE INDEX IF NOT EXISTS files_sha ON files(sha256);
CREATE INDEX IF NOT EXISTS files_item ON files(item_id);
CREATE TABLE IF NOT EXISTS sections (
  item_id TEXT, ord INTEGER, level INTEGER, number TEXT, heading TEXT,
  start INTEGER, "end" INTEGER, tokens INTEGER
);
CREATE INDEX IF NOT EXISTS sections_item ON sections(item_id);
CREATE VIRTUAL TABLE IF NOT EXISTS fts USING fts5(
  item_id UNINDEXED, title, authors, abstract, tags, notes, content,
  tokenize = 'porter unicode61'
);
CREATE TABLE IF NOT EXISTS jobs (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  item_id TEXT NOT NULL, kind TEXT NOT NULL, status TEXT NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0, error TEXT,
  created TEXT, started TEXT, finished TEXT
);
CREATE INDEX IF NOT EXISTS jobs_status ON jobs(status);
"#;

pub struct Index {
    pub conn: Connection,
}

/// Everything about one item the index needs, gathered from its folder.
pub struct ItemDoc<'a> {
    pub meta: &'a Meta,
    pub notes: Option<&'a str>,
    pub content: Option<&'a str>,
    pub sections: &'a [Section],
    pub meta_mtime: i64,
    pub notes_mtime: i64,
    pub content_mtime: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub id: String,
    pub title: String,
    pub authors: String,
    pub year: Option<i64>,
    pub kind: String,
    #[serde(rename = "type")]
    pub csl_type: String,
    pub tags: Vec<String>,
    pub conversion: String,
    pub needs_review: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct Query {
    pub text: Option<String>,
    /// Raw FTS5 syntax instead of quoting each term.
    pub raw: bool,
    pub tags: Vec<String>,
    pub not_tags: Vec<String>,
    pub kind: Option<String>,
    pub year_from: Option<i64>,
    pub year_to: Option<i64>,
    pub needs_review: Option<bool>,
    pub conversion: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Stamp {
    pub id: String,
    pub meta_mtime: i64,
    pub notes_mtime: i64,
    pub content_mtime: i64,
}

impl Index {
    pub fn open(path: &Path) -> Result<Index> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(15))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SCHEMA)?;
        let v: Option<String> = conn
            .query_row("SELECT value FROM kv WHERE key='schema'", [], |r| r.get(0))
            .optional()?;
        if v.is_none() {
            conn.execute(
                "INSERT INTO kv(key, value) VALUES('schema', ?1)",
                [SCHEMA_VERSION.to_string()],
            )?;
        }
        Ok(Index { conn })
    }

    pub fn stamps(&self) -> Result<Vec<Stamp>> {
        let mut st = self
            .conn
            .prepare("SELECT id, meta_mtime, notes_mtime, content_mtime FROM items")?;
        let rows = st.query_map([], |r| {
            Ok(Stamp {
                id: r.get(0)?,
                meta_mtime: r.get(1)?,
                notes_mtime: r.get(2)?,
                content_mtime: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn exists(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT 1 FROM items WHERE id=?1", [id], |_| Ok(()))
            .optional()?
            .is_some())
    }

    pub fn all_ids(&self) -> Result<Vec<String>> {
        let mut st = self.conn.prepare("SELECT id FROM items ORDER BY id")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        for t in [
            "items WHERE id",
            "ids WHERE item_id",
            "authors WHERE item_id",
            "tags WHERE item_id",
            "files WHERE item_id",
            "sections WHERE item_id",
            "fts WHERE item_id",
        ] {
            self.conn.execute(&format!("DELETE FROM {t}=?1"), [id])?;
        }
        Ok(())
    }

    pub fn upsert(&mut self, doc: &ItemDoc) -> Result<()> {
        let m = doc.meta;
        let id = &m.stacks.id;
        let tx = self.conn.transaction()?;
        for t in [
            "items WHERE id",
            "ids WHERE item_id",
            "authors WHERE item_id",
            "tags WHERE item_id",
            "files WHERE item_id",
            "sections WHERE item_id",
            "fts WHERE item_id",
        ] {
            tx.execute(&format!("DELETE FROM {t}=?1"), [id])?;
        }
        let authors: Vec<String> = m.author.iter().map(|a| a.display()).collect();
        let doi = m
            .stacks
            .identifiers
            .doi
            .clone()
            .or(m.doi.clone())
            .map(|d| d.to_lowercase());
        let content_tokens = doc
            .content
            .map(|c| crate::outline::estimate_tokens(c) as i64);
        tx.execute(
            "INSERT INTO items(id, kind, type, title, norm_title, year, container, doi, arxiv, url, added,
               conversion_status, needs_review, authors, content_tokens, meta_mtime, notes_mtime, content_mtime)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
            params![
                id,
                m.stacks.kind.as_str(),
                m.csl_type,
                m.title,
                crate::ident::norm_title(&m.title),
                m.year(),
                m.container_title,
                doi,
                m.stacks.identifiers.arxiv,
                m.url,
                m.stacks.added,
                m.stacks.conversion.status.as_str(),
                m.stacks.needs_review,
                m.authors_short(),
                content_tokens,
                doc.meta_mtime,
                doc.notes_mtime,
                doc.content_mtime,
            ],
        )?;
        let mut ids: Vec<(&str, String)> = Vec::new();
        if let Some(d) = &m.doi {
            ids.push(("doi", d.to_lowercase()));
        }
        if let Some(d) = &m.stacks.identifiers.doi {
            ids.push(("doi", d.to_lowercase()));
        }
        if let Some(a) = &m.stacks.identifiers.arxiv {
            ids.push(("arxiv", a.clone()));
            ids.push(("doi", format!("10.48550/arxiv.{a}")));
        }
        // Web items dedup by normalized URL (papers use DOI/arXiv/title).
        if m.stacks.kind != crate::meta::Kind::Paper {
            for u in [m.url.as_deref(), m.stacks.source.as_deref()]
                .into_iter()
                .flatten()
            {
                if let Some(n) = crate::web::normalize_url(u) {
                    ids.push(("url", n));
                }
            }
        }
        ids.sort();
        ids.dedup();
        for (scheme, value) in ids {
            tx.execute(
                "INSERT INTO ids(item_id, scheme, value) VALUES(?1,?2,?3)",
                params![id, scheme, value],
            )?;
        }
        for (i, a) in m.author.iter().enumerate() {
            tx.execute(
                "INSERT INTO authors(item_id, pos, family, given) VALUES(?1,?2,?3,?4)",
                params![id, i as i64, a.family_or_literal(), a.given],
            )?;
        }
        for t in &m.stacks.tags {
            tx.execute(
                "INSERT INTO tags(item_id, tag) VALUES(?1,?2)",
                params![id, t],
            )?;
        }
        for f in &m.stacks.files {
            tx.execute(
                "INSERT INTO files(item_id, path, role, sha256, label, source) VALUES(?1,?2,?3,?4,?5,?6)",
                params![id, f.path, f.role.as_str(), f.sha256, f.label, f.source],
            )?;
        }
        for s in doc.sections {
            tx.execute(
                "INSERT INTO sections(item_id, ord, level, number, heading, start, \"end\", tokens) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                params![id, s.ord as i64, s.level as i64, s.number, s.heading, s.start as i64, s.end as i64, s.tokens as i64],
            )?;
        }
        tx.execute(
            "INSERT INTO fts(item_id, title, authors, abstract, tags, notes, content) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![
                id,
                m.title,
                authors.join("; "),
                m.abstract_,
                m.stacks.tags.join(" "),
                doc.notes,
                doc.content.map(|c| &c[crate::outline::body_start(c)..]),
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Find an existing item by identifier (doi/arxiv) or normalized title + year.
    pub fn find_duplicate(
        &self,
        doi: Option<&str>,
        arxiv: Option<&str>,
        title: &str,
        year: Option<i64>,
    ) -> Result<Option<String>> {
        let mut probe: Vec<(&str, String)> = Vec::new();
        if let Some(d) = doi {
            probe.push(("doi", d.to_lowercase()));
        }
        if let Some(a) = arxiv {
            probe.push(("arxiv", a.to_string()));
        }
        for (scheme, value) in &probe {
            let hit: Option<String> = self
                .conn
                .query_row(
                    "SELECT item_id FROM ids WHERE scheme=?1 AND value=?2 LIMIT 1",
                    params![scheme, value],
                    |r| r.get(0),
                )
                .optional()?;
            if hit.is_some() {
                return Ok(hit);
            }
        }
        let nt = crate::ident::norm_title(title);
        if nt.split(' ').count() >= 3 {
            let mut st = self
                .conn
                .prepare("SELECT id, year FROM items WHERE norm_title=?1")?;
            let rows: Vec<(String, Option<i64>)> = st
                .query_map([&nt], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?;
            for (id, y) in rows {
                // Preprint and published versions are often a year apart.
                let close = match (y, year) {
                    (Some(a), Some(b)) => (a - b).abs() <= 1,
                    _ => true,
                };
                if close {
                    return Ok(Some(id));
                }
            }
        }
        Ok(None)
    }

    /// Find a web item by (normalized) URL.
    pub fn find_by_url(&self, url: &str) -> Result<Option<String>> {
        let Some(n) = crate::web::normalize_url(url) else {
            return Ok(None);
        };
        Ok(self
            .conn
            .query_row(
                "SELECT item_id FROM ids WHERE scheme='url' AND value=?1 LIMIT 1",
                [n],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn find_by_sha(&self, sha: &str) -> Result<Option<(String, String)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT item_id, path FROM files WHERE sha256=?1 LIMIT 1",
                [sha],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn sections(&self, id: &str) -> Result<Vec<Section>> {
        let mut st = self.conn.prepare(
            "SELECT ord, level, number, heading, start, \"end\", tokens FROM sections WHERE item_id=?1 ORDER BY ord",
        )?;
        let rows = st.query_map([id], |r| {
            Ok(Section {
                ord: r.get::<_, i64>(0)? as usize,
                level: r.get::<_, i64>(1)? as u8,
                number: r.get(2)?,
                heading: r.get(3)?,
                start: r.get::<_, i64>(4)? as usize,
                end: r.get::<_, i64>(5)? as usize,
                tokens: r.get::<_, i64>(6)? as usize,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn tag_counts(&self, prefix: Option<&str>) -> Result<Vec<(String, i64)>> {
        let mut out = Vec::new();
        let mut st = self.conn.prepare(
            "SELECT tag, COUNT(*) FROM tags
             WHERE ?1 IS NULL OR tag = ?1 OR substr(tag, 1, length(?1) + 1) = ?1 || '/'
             GROUP BY tag ORDER BY tag",
        )?;
        let rows = st.query_map([prefix], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn search(&self, q: &Query) -> Result<Vec<Hit>> {
        let mut sql = String::from(
            "SELECT i.id, i.title, i.authors, i.year, i.kind, i.type, i.conversion_status, i.needs_review",
        );
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        let fts_query = q
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| if q.raw { t.to_string() } else { fts_quote(t) });
        if let Some(fq) = &fts_query {
            sql.push_str(", snippet(fts, -1, '[', ']', '…', 16), bm25(fts, 0, 10.0, 5.0, 3.0, 3.0, 2.0, 1.0) AS score FROM fts JOIN items i ON i.id = fts.item_id WHERE fts MATCH ?");
            args.push(fq.clone().into());
        } else {
            sql.push_str(", NULL, NULL FROM items i WHERE 1=1");
        }
        for t in &q.tags {
            sql.push_str(" AND EXISTS (SELECT 1 FROM tags t WHERE t.item_id = i.id AND (t.tag = ? OR substr(t.tag, 1, length(?) + 1) = ? || '/'))");
            for _ in 0..3 {
                args.push(t.clone().into());
            }
        }
        for t in &q.not_tags {
            sql.push_str(" AND NOT EXISTS (SELECT 1 FROM tags t WHERE t.item_id = i.id AND (t.tag = ? OR substr(t.tag, 1, length(?) + 1) = ? || '/'))");
            for _ in 0..3 {
                args.push(t.clone().into());
            }
        }
        if let Some(k) = &q.kind {
            sql.push_str(" AND i.kind = ?");
            args.push(k.clone().into());
        }
        if let Some(y) = q.year_from {
            sql.push_str(" AND i.year >= ?");
            args.push(y.into());
        }
        if let Some(y) = q.year_to {
            sql.push_str(" AND i.year <= ?");
            args.push(y.into());
        }
        if let Some(nr) = q.needs_review {
            sql.push_str(" AND i.needs_review = ?");
            args.push((nr as i64).into());
        }
        if let Some(c) = &q.conversion {
            sql.push_str(" AND i.conversion_status = ?");
            args.push(c.clone().into());
        }
        if fts_query.is_some() {
            sql.push_str(" ORDER BY score");
        } else {
            sql.push_str(" ORDER BY i.added DESC, i.id");
        }
        sql.push_str(&format!(
            " LIMIT {}",
            if q.limit == 0 { 50 } else { q.limit }
        ));

        let mut st = self.conn.prepare(&sql)?;
        let rows = st
            .query_map(rusqlite::params_from_iter(args.iter()), |r| {
                Ok(Hit {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    authors: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    year: r.get(3)?,
                    kind: r.get(4)?,
                    csl_type: r.get(5)?,
                    conversion: r.get(6)?,
                    needs_review: r.get(7)?,
                    snippet: r.get(8)?,
                    score: r.get::<_, Option<f64>>(9)?.map(|s| -s),
                    tags: Vec::new(),
                })
            })
            .map_err(|e| map_fts_err(e, q.raw))?;
        let mut hits = Vec::new();
        for h in rows {
            hits.push(h.map_err(|e| map_fts_err(e, q.raw))?);
        }
        let mut tst = self
            .conn
            .prepare("SELECT tag FROM tags WHERE item_id=?1 ORDER BY rowid")?;
        for h in &mut hits {
            h.tags = tst
                .query_map([&h.id], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
        }
        Ok(hits)
    }
}

fn map_fts_err(e: rusqlite::Error, raw: bool) -> Error {
    if raw {
        Error::invalid(format!("bad FTS5 query: {e}"))
    } else {
        e.into()
    }
}

/// Quote each whitespace-separated term so punctuation can't break FTS5 syntax.
/// A trailing `*` on a term is kept as a prefix query.
fn fts_quote(text: &str) -> String {
    text.split_whitespace()
        .map(|t| {
            let (body, star) = match t.strip_suffix('*') {
                Some(b) if !b.is_empty() => (b, "*"),
                _ => (t, ""),
            };
            format!("\"{}\"{star}", body.replace('"', "\"\""))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ---- jobs ----

#[derive(Debug, Clone, Serialize)]
pub struct Job {
    pub id: i64,
    pub item_id: String,
    pub kind: String,
    pub status: String,
    pub attempts: i64,
    pub error: Option<String>,
    pub created: Option<String>,
    pub started: Option<String>,
    pub finished: Option<String>,
}

fn job_row(r: &rusqlite::Row) -> rusqlite::Result<Job> {
    Ok(Job {
        id: r.get(0)?,
        item_id: r.get(1)?,
        kind: r.get(2)?,
        status: r.get(3)?,
        attempts: r.get(4)?,
        error: r.get(5)?,
        created: r.get(6)?,
        started: r.get(7)?,
        finished: r.get(8)?,
    })
}

const JOB_COLS: &str = "id, item_id, kind, status, attempts, error, created, started, finished";

impl Index {
    /// Enqueue a job unless one is already queued/running for the item. Returns the job id.
    pub fn enqueue(&self, item_id: &str, kind: &str) -> Result<i64> {
        let existing: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM jobs WHERE item_id=?1 AND kind=?2 AND status IN ('queued','running') ORDER BY id LIMIT 1",
                params![item_id, kind],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            return Ok(id);
        }
        self.conn.execute(
            "INSERT INTO jobs(item_id, kind, status, created) VALUES(?1, ?2, 'queued', ?3)",
            params![item_id, kind, crate::fsutil::now_rfc3339()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Atomically claim the oldest queued job.
    pub fn claim_job(&self) -> Result<Option<Job>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "UPDATE jobs SET status='running', attempts=attempts+1, started=?1
                     WHERE id = (SELECT id FROM jobs WHERE status='queued' ORDER BY id LIMIT 1)
                     RETURNING {JOB_COLS}"
                ),
                [crate::fsutil::now_rfc3339()],
                job_row,
            )
            .optional()?)
    }

    pub fn finish_job(&self, id: i64, error: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE jobs SET status=?2, error=?3, finished=?4 WHERE id=?1",
            params![
                id,
                if error.is_some() { "failed" } else { "done" },
                error,
                crate::fsutil::now_rfc3339()
            ],
        )?;
        Ok(())
    }

    /// Called by a worker holding the lock: any 'running' job is left over from a crash.
    pub fn requeue_stale(&self) -> Result<usize> {
        Ok(self
            .conn
            .execute("UPDATE jobs SET status='queued' WHERE status='running'", [])?)
    }

    pub fn job(&self, id: i64) -> Result<Option<Job>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {JOB_COLS} FROM jobs WHERE id=?1"),
                [id],
                job_row,
            )
            .optional()?)
    }

    pub fn jobs(&self, all: bool, limit: usize) -> Result<Vec<Job>> {
        let filter = if all {
            ""
        } else {
            "WHERE status IN ('queued','running','failed')"
        };
        let mut st = self.conn.prepare(&format!(
            "SELECT {JOB_COLS} FROM jobs {filter} ORDER BY id DESC LIMIT {limit}"
        ))?;
        let rows = st.query_map([], job_row)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn pending_jobs(&self) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM jobs WHERE status IN ('queued','running')",
            [],
            |r| r.get(0),
        )?)
    }

    pub fn cancel_jobs(&self, item_id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM jobs WHERE item_id=?1 AND status='queued'",
            [item_id],
        )?;
        Ok(())
    }

    /// Is a job for this item currently being processed?
    pub fn job_running(&self, item_id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM jobs WHERE item_id=?1 AND status='running' LIMIT 1",
                [item_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Point job records at a renamed item.
    pub fn rename_jobs(&self, old: &str, new: &str) -> Result<()> {
        self.conn
            .execute("UPDATE jobs SET item_id=?2 WHERE item_id=?1", [old, new])?;
        Ok(())
    }

    pub fn clear_finished_jobs(&self) -> Result<usize> {
        Ok(self
            .conn
            .execute("DELETE FROM jobs WHERE status IN ('done','failed')", [])?)
    }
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
