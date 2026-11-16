use crate::config::{Config, CONFIG_FILE, DEFAULT_CONFIG};
use crate::error::{Context, Error, Result};
use crate::fsutil::{atomic_write, mtime_ns};
use crate::index::{Index, ItemDoc};
use crate::meta::{Meta, META_FILE};
use crate::outline;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const CONTENT_FILE: &str = "content.md";
pub const NOTES_FILE: &str = "notes.md";

pub const MINERU_SH: &str = include_str!("../../../converters/mineru.sh");
pub const DEFUDDLE_SH: &str = include_str!("../../../converters/defuddle.sh");
/// Agent guide; also shipped as a Claude Code skill (skills/stacks/SKILL.md).
pub const AGENTS_MD: &str = include_str!("../../../skills/stacks/AGENTS.md");

pub struct Library {
    pub root: PathBuf,
    pub config: Config,
    pub index: Index,
}

#[derive(Debug, Default, serde::Serialize)]
pub struct SyncReport {
    pub updated: Vec<String>,
    pub removed: Vec<String>,
    pub errors: Vec<(String, String)>,
}

impl Library {
    /// Create a new library at `root` (idempotent for existing libraries).
    pub fn init(root: &Path) -> Result<Library> {
        std::fs::create_dir_all(root.join("items"))?;
        std::fs::create_dir_all(root.join(".stacks/trash"))?;
        std::fs::create_dir_all(root.join(".stacks/tmp"))?;
        std::fs::create_dir_all(root.join(".stacks/logs"))?;
        let cfg = root.join(CONFIG_FILE);
        if !cfg.exists() {
            atomic_write(&cfg, DEFAULT_CONFIG.as_bytes())?;
        }
        let gi = root.join(".gitignore");
        if !gi.exists() {
            atomic_write(&gi, b".stacks/\n")?;
        }
        let agents = root.join("AGENTS.md");
        if !agents.exists() {
            atomic_write(&agents, AGENTS_MD.as_bytes())?;
        }
        let conv = root.join("converters");
        std::fs::create_dir_all(&conv)?;
        for (name, body) in [("mineru.sh", MINERU_SH), ("defuddle.sh", DEFUDDLE_SH)] {
            let p = conv.join(name);
            if !p.exists() {
                atomic_write(&p, body.as_bytes())?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))?;
                }
            }
        }
        Library::open(root)
    }

    /// Open an existing library and bring the index up to date with the folders.
    pub fn open(root: &Path) -> Result<Library> {
        let mut lib = Library::open_no_sync(root)?;
        lib.sync()?;
        Ok(lib)
    }

    pub fn open_no_sync(root: &Path) -> Result<Library> {
        let root = root
            .canonicalize()
            .ctx(|| format!("library {}", root.display()))?;
        if !root.join(CONFIG_FILE).is_file() {
            return Err(Error::config(format!(
                "{} is not a stacks library (no {CONFIG_FILE}); run `stacks init`",
                root.display()
            )));
        }
        let config = Config::load(&root)?;
        for d in [".stacks/tmp", ".stacks/trash", ".stacks/logs"] {
            std::fs::create_dir_all(root.join(d))?;
        }
        let index = Index::open(&root.join(".stacks/index.sqlite"))?;
        Ok(Library {
            root,
            config,
            index,
        })
    }

    /// Locate the library: explicit path, else $STACKS_LIBRARY, else walk up from cwd, else ~/Stacks.
    pub fn discover(explicit: Option<&Path>) -> PathBuf {
        if let Some(p) = explicit {
            return p.to_path_buf();
        }
        if let Some(p) = std::env::var_os("STACKS_LIBRARY") {
            return PathBuf::from(p);
        }
        if let Ok(cwd) = std::env::current_dir() {
            let mut d: Option<&Path> = Some(&cwd);
            while let Some(dir) = d {
                if dir.join(CONFIG_FILE).is_file() && dir.join("items").is_dir() {
                    return dir.to_path_buf();
                }
                d = dir.parent();
            }
        }
        std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join("Stacks"))
            .unwrap_or_else(|| PathBuf::from("Stacks"))
    }

    // ---- paths ----

    pub fn items_dir(&self) -> PathBuf {
        self.root.join("items")
    }
    pub fn item_dir(&self, key: &str) -> PathBuf {
        self.items_dir().join(key)
    }
    pub fn meta_path(&self, key: &str) -> PathBuf {
        self.item_dir(key).join(META_FILE)
    }
    pub fn content_path(&self, key: &str) -> PathBuf {
        self.item_dir(key).join(CONTENT_FILE)
    }
    pub fn notes_path(&self, key: &str) -> PathBuf {
        self.item_dir(key).join(NOTES_FILE)
    }
    pub fn state_dir(&self) -> PathBuf {
        self.root.join(".stacks")
    }
    pub fn tmp_dir(&self) -> PathBuf {
        self.state_dir().join("tmp")
    }

    // ---- items ----

    pub fn item_exists(&self, key: &str) -> bool {
        self.meta_path(key).is_file()
    }

    /// Resolve a user-given key: exact match, DOI/arXiv id, else unique citekey prefix.
    pub fn resolve_key(&self, key: &str) -> Result<String> {
        if self.item_exists(key) {
            return Ok(key.to_string());
        }
        // Accept identifiers too: DOI, arXiv id/URL.
        let by_id = match crate::ident::detect(key) {
            Some(crate::ident::Input::Doi(d)) => {
                self.index.find_duplicate(Some(&d), None, "", None)?
            }
            Some(crate::ident::Input::Arxiv { id, .. }) => {
                self.index.find_duplicate(None, Some(&id), "", None)?
            }
            _ => None,
        };
        if let Some(id) = by_id {
            return Ok(id);
        }
        let ids = self.index.all_ids()?;
        let matches: Vec<&String> = ids.iter().filter(|i| i.starts_with(key)).collect();
        match matches.len() {
            1 => Ok(matches[0].clone()),
            0 => Err(Error::not_found(format!("no item '{key}'"))),
            _ => Err(Error::invalid(format!(
                "'{key}' is ambiguous: {}",
                matches
                    .iter()
                    .take(10)
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    pub fn load(&self, key: &str) -> Result<Meta> {
        let p = self.meta_path(key);
        let text = std::fs::read_to_string(&p).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Error::not_found(format!("no item '{key}'"))
            } else {
                e.into()
            }
        })?;
        let mut m = Meta::parse(&text).ctx(|| key.to_string())?;
        // Folder name is authoritative.
        m.stacks.id = key.to_string();
        Ok(m)
    }

    /// Write meta.toml atomically and refresh the index for this item.
    pub fn save(&mut self, meta: &Meta) -> Result<()> {
        let key = meta.stacks.id.clone();
        atomic_write(&self.meta_path(&key), meta.to_toml()?.as_bytes())?;
        self.reindex_item(&key)
    }

    /// Re-read one item's files and update the index.
    pub fn reindex_item(&mut self, key: &str) -> Result<()> {
        let meta = self.load(key)?;
        let notes_p = self.notes_path(key);
        let content_p = self.content_path(key);
        let notes = std::fs::read_to_string(&notes_p).ok();
        let content = std::fs::read_to_string(&content_p).ok();
        let sections = content.as_deref().map(outline::outline).unwrap_or_default();
        let doc = ItemDoc {
            meta: &meta,
            notes: notes.as_deref(),
            content: content.as_deref(),
            sections: &sections,
            meta_mtime: mtime_ns(&self.meta_path(key)),
            notes_mtime: mtime_ns(&notes_p),
            content_mtime: mtime_ns(&content_p),
        };
        self.index.upsert(&doc)
    }

    /// Cheap freshness check: reindex items whose files changed on disk, drop removed ones.
    pub fn sync(&mut self) -> Result<SyncReport> {
        let mut report = SyncReport::default();
        let stamps: HashMap<String, (i64, i64, i64)> = self
            .index
            .stamps()?
            .into_iter()
            .map(|s| (s.id, (s.meta_mtime, s.notes_mtime, s.content_mtime)))
            .collect();
        let mut seen = std::collections::HashSet::new();
        let entries = match std::fs::read_dir(self.items_dir()) {
            Ok(e) => e,
            Err(_) => return Ok(report),
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || !entry.path().join(META_FILE).is_file() {
                continue;
            }
            seen.insert(name.clone());
            let now = (
                mtime_ns(&self.meta_path(&name)),
                mtime_ns(&self.notes_path(&name)),
                mtime_ns(&self.content_path(&name)),
            );
            if stamps.get(&name) != Some(&now) {
                match self.reindex_item(&name) {
                    Ok(()) => report.updated.push(name),
                    Err(e) => report.errors.push((name, e.message)),
                }
            }
        }
        for id in stamps.keys() {
            if !seen.contains(id) {
                self.index.remove(id)?;
                report.removed.push(id.clone());
            }
        }
        Ok(report)
    }

    /// Drop and rebuild the whole index from the folders (jobs are kept).
    pub fn reindex_all(&mut self) -> Result<SyncReport> {
        for id in self.index.all_ids()? {
            self.index.remove(&id)?;
        }
        self.sync()
    }

    /// Move an item folder to `.stacks/trash/<key>-<timestamp>`.
    pub fn trash(&mut self, key: &str) -> Result<PathBuf> {
        let src = self.item_dir(key);
        if !src.is_dir() {
            return Err(Error::not_found(format!("no item '{key}'")));
        }
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S");
        let dst = self
            .state_dir()
            .join("trash")
            .join(format!("{key}-{stamp}"));
        std::fs::rename(&src, &dst)?;
        self.index.remove(key)?;
        self.index.cancel_jobs(key)?;
        Ok(dst)
    }

    pub fn taken(&self, key: &str) -> bool {
        self.item_dir(key).exists()
    }
}
