//! A library on disk: `stacks.toml`, `items/<key>/`, and the `.stacks/` state directory.

use crate::config::{Config, CONFIG_FILE, DEFAULT_CONFIG};
use crate::error::Result;
use crate::ident::{self, Input};
use crate::index::Index;
use crate::meta::Meta;
use crate::util::{atomic_write, is_inside, mtime};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub const META: &str = "meta.toml";
pub const CONTENT: &str = "content.md";
pub const NOTES: &str = "notes.md";

/// The agent guide, printed by `stacks guide`; also part of the Claude Code skill.
pub const AGENTS_MD: &str = include_str!("../skills/stacks/AGENTS.md");
const CONVERTERS: [(&str, &str); 2] = [
    ("mineru.sh", include_str!("../converters/mineru.sh")),
    ("defuddle.sh", include_str!("../converters/defuddle.sh")),
];

pub struct Library {
    pub root: PathBuf,
    pub config: Config,
    pub index: Index,
}

impl Library {
    /// Create a library at `root`; existing files are left alone.
    pub fn init(root: &Path) -> Result<Library> {
        std::fs::create_dir_all(root.join("items"))?;
        let mut files = vec![
            (CONFIG_FILE.to_string(), DEFAULT_CONFIG),
            (".gitignore".into(), ".stacks/\n"),
        ];
        files.extend(CONVERTERS.map(|(name, body)| (format!("converters/{name}"), body)));
        for (rel, body) in files {
            let path = root.join(&rel);
            if path.exists() {
                continue;
            }
            atomic_write(&path, body.as_bytes())?;
            #[cfg(unix)]
            if rel.ends_with(".sh") {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
            }
        }
        Library::open(root)
    }

    /// Open an existing library. Call [`Library::sync`] to pick up edits made on disk.
    pub fn open(root: &Path) -> Result<Library> {
        let root = root
            .canonicalize()
            .map_err(|e| err!(Config, "library {}: {e}", root.display()))?;
        if !root.join(CONFIG_FILE).is_file() {
            return Err(err!(
                Config,
                "{} is not a stacks library (no {CONFIG_FILE}); run `stacks init`",
                root.display()
            ));
        }
        let config = Config::load(&root)?;
        for dir in ["tmp", "trash", "logs"] {
            std::fs::create_dir_all(root.join(".stacks").join(dir))?;
        }
        let index = Index::open(&root.join(".stacks/index.sqlite"))?;
        Ok(Library {
            root,
            config,
            index,
        })
    }

    /// The library root: `explicit`, else $STACKS_LIBRARY, else an enclosing library
    /// directory, else ~/Stacks.
    pub fn discover(explicit: Option<&Path>) -> PathBuf {
        if let Some(p) = explicit
            .map(Path::to_path_buf)
            .or(std::env::var_os("STACKS_LIBRARY").map(PathBuf::from))
        {
            return p;
        }
        let cwd = std::env::current_dir().unwrap_or_default();
        cwd.ancestors()
            .find(|d| d.join(CONFIG_FILE).is_file() && d.join("items").is_dir())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Stacks")
            })
    }

    pub fn dir(&self, key: &str) -> PathBuf {
        self.root.join("items").join(key)
    }

    pub fn path(&self, key: &str, file: &str) -> PathBuf {
        self.dir(key).join(file)
    }

    /// `.stacks/<name>`: index, tmp, trash, logs, worker.lock.
    pub fn state(&self, name: &str) -> PathBuf {
        self.root.join(".stacks").join(name)
    }

    pub fn exists(&self, key: &str) -> bool {
        self.path(key, META).is_file()
    }

    pub fn read(&self, key: &str, file: &str) -> Option<String> {
        std::fs::read_to_string(self.path(key, file)).ok()
    }

    /// Resolve what the user typed: a citekey, a DOI, arXiv id, PubMed id or ISBN, or a unique
    /// key prefix.
    pub fn resolve_key(&self, s: &str) -> Result<String> {
        if self.exists(s) {
            return Ok(s.into());
        }
        let by_id = match ident::detect(s) {
            Some(Input::Doi(d)) => self.index.find("doi", &d)?,
            Some(Input::Arxiv { id, .. }) => self.index.find("arxiv", &id)?,
            Some(Input::Pmid(p)) => self.index.find("pmid", &p)?,
            Some(Input::Isbn(i)) => self.index.find("isbn", &i)?,
            _ => None,
        };
        if let Some(key) = by_id {
            return Ok(key);
        }
        match self.index.keys_with_prefix(s, 10)?.as_slice() {
            [] => Err(err!(NotFound, "no item '{s}'")),
            [one] => Ok(one.clone()),
            many => Err(err!(
                InvalidInput,
                "'{s}' is ambiguous: {}",
                many.join(", ")
            )),
        }
    }

    pub fn load(&self, key: &str) -> Result<Meta> {
        let text = std::fs::read_to_string(self.path(key, META)).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => err!(NotFound, "no item '{key}'"),
            _ => e.into(),
        })?;
        let mut m = Meta::parse(&text).map_err(|e| err!(InvalidInput, "{key}: {}", e.message))?;
        m.key = key.into();
        if let Some(f) = m.stacks.files.iter().find(|f| !is_inside(&f.path)) {
            return Err(err!(
                InvalidInput,
                "{key}: file path '{}' must stay inside the item folder",
                f.path
            ));
        }
        Ok(m)
    }

    /// Write meta.toml and reindex the item.
    pub fn save(&self, meta: &Meta) -> Result<()> {
        atomic_write(&self.path(&meta.key, META), meta.to_toml().as_bytes())?;
        self.reindex(&meta.key)
    }

    /// Re-read one item's folder into the index.
    pub fn reindex(&self, key: &str) -> Result<()> {
        let meta = self.load(key)?;
        let (notes, content) = (self.read(key, NOTES), self.read(key, CONTENT));
        self.index.upsert(
            &meta,
            notes.as_deref(),
            content.as_deref(),
            content
                .as_deref()
                .and_then(|c| {
                    crate::outline::figures(c, &self.dir(key))
                        .into_iter()
                        .next()
                })
                .map(|f| f.path),
            &self.stamp(key),
        )
    }

    fn stamp(&self, key: &str) -> String {
        let [m, n, c] = [META, NOTES, CONTENT].map(|f| mtime(&self.path(key, f)));
        format!("{m}:{n}:{c}")
    }

    /// Bring the index up to date with the folders: reindex items whose files changed
    /// (cheap mtime check) and drop removed ones. Returns items that failed to index.
    pub fn sync(&self) -> Result<Vec<(String, String)>> {
        let stamps = self.index.stamps()?;
        let mut seen = HashSet::new();
        let mut errors = Vec::new();
        for entry in std::fs::read_dir(self.root.join("items"))?.flatten() {
            let key = entry.file_name().to_string_lossy().into_owned();
            if key.starts_with('.') || !self.exists(&key) {
                continue;
            }
            if stamps.get(&key) != Some(&self.stamp(&key)) {
                if let Err(e) = self.reindex(&key) {
                    self.index.remove(&key)?;
                    errors.push((key.clone(), e.message));
                }
            }
            seen.insert(key);
        }
        for key in stamps.keys().filter(|k| !seen.contains(*k)) {
            self.index.remove(key)?;
        }
        Ok(errors)
    }
}
