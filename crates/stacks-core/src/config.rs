use crate::error::{Context, Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const CONFIG_FILE: &str = "stacks.toml";

/// Template written by `stacks init`.
pub const DEFAULT_CONFIG: &str = include_str!("../assets/stacks.toml");

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub citekey: CitekeyConfig,
    pub converters: Converters,
    pub network: Network,
    pub tools: Tools,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CitekeyConfig {
    /// Placeholders: {author} {year} {title}
    pub format: String,
}

impl Default for CitekeyConfig {
    fn default() -> Self {
        CitekeyConfig {
            format: "{author}{year}{title}".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Converters {
    pub pdf: Vec<String>,
    pub html: Vec<String>,
    #[serde(rename = "arxiv-html")]
    pub arxiv_html: Vec<String>,
    pub timeout_secs: u64,
}

impl Default for Converters {
    fn default() -> Self {
        Converters {
            pdf: vec!["converters/mineru.sh".into()],
            html: vec!["converters/defuddle.sh".into()],
            arxiv_html: vec!["converters/defuddle.sh".into()],
            timeout_secs: 3600,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Network {
    pub enabled: bool,
    pub user_agent: String,
    pub timeout_secs: u64,
    pub semantic_scholar: bool,
    /// Unpaywall requires an email; leave unset to disable Unpaywall lookups.
    pub unpaywall_email: Option<String>,
    /// Fetch arXiv's LaTeXML HTML and prefer it over the PDF for conversion.
    pub arxiv_html: bool,
}

impl Default for Network {
    fn default() -> Self {
        Network {
            enabled: true,
            user_agent: format!(
                "stacks/{} (local literature manager)",
                env!("CARGO_PKG_VERSION")
            ),
            timeout_secs: 60,
            semantic_scholar: true,
            unpaywall_email: None,
            arxiv_html: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Tools {
    pub pdftotext: String,
    pub pdfinfo: String,
    /// Single-file web snapshots; set to "" to store raw HTML instead.
    pub monolith: String,
}

impl Default for Tools {
    fn default() -> Self {
        Tools {
            pdftotext: "pdftotext".into(),
            pdfinfo: "pdfinfo".into(),
            monolith: "monolith".into(),
        }
    }
}

impl Config {
    pub fn load(root: &Path) -> Result<Config> {
        let path = root.join(CONFIG_FILE);
        let text = std::fs::read_to_string(&path).ctx(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).map_err(|e| Error::config(format!("{}: {e}", path.display())))
    }
}

/// Resolve a converter/tool command: `~` expands to $HOME; a relative path containing
/// a `/` is resolved against the library root; bare names are looked up on PATH.
pub fn resolve_command(root: &Path, cmd: &str) -> PathBuf {
    if let Some(rest) = cmd.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    let p = Path::new(cmd);
    if p.is_absolute() {
        p.to_path_buf()
    } else if cmd.contains('/') {
        root.join(p)
    } else {
        p.to_path_buf()
    }
}

/// Find an executable on PATH (or check an explicit path).
pub fn which(cmd: &Path) -> Option<PathBuf> {
    if cmd.components().count() > 1 {
        return cmd.is_file().then(|| cmd.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(cmd))
        .find(|p| p.is_file())
}
