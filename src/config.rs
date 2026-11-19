//! `stacks.toml`: library configuration. Every field has a default.

use crate::error::Result;
use serde::Deserialize;
use std::path::Path;

pub const CONFIG_FILE: &str = "stacks.toml";

/// Template written by `stacks init`.
pub const DEFAULT_CONFIG: &str = include_str!("../assets/stacks.toml");

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub citekey: Citekey,
    pub converters: Converters,
    pub network: Network,
    pub tools: Tools,
    pub web: Web,
}

/// `stacks serve`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Web {
    /// Address to listen on. There is no login: only bind to networks you trust.
    pub bind: String,
    /// Tags under this prefix are shown as collections (`collection/ethics/...`).
    pub collections: String,
    /// Names the server answers to besides IP addresses and `localhost`.
    pub hosts: Vec<String>,
}

impl Default for Web {
    fn default() -> Self {
        Web {
            bind: "127.0.0.1:7878".into(),
            collections: "collection".into(),
            hosts: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Citekey {
    /// Placeholders: {author} {year} {title}.
    pub format: String,
}

/// Converter commands, run as `<command...> <input-file> <out-dir>`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Converters {
    pub pdf: Vec<String>,
    /// Used for web pages and arXiv's HTML rendering.
    pub html: Vec<String>,
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Network {
    pub enabled: bool,
    pub timeout_secs: u64,
    /// Unpaywall needs a contact email; unset disables Unpaywall lookups.
    pub unpaywall_email: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Tools {
    /// Single-file web snapshots; "" stores fetched HTML as-is.
    pub monolith: String,
}

impl Default for Citekey {
    fn default() -> Self {
        Citekey {
            format: "{author}{year}{title}".into(),
        }
    }
}

impl Default for Converters {
    fn default() -> Self {
        Converters {
            pdf: vec!["converters/mineru.sh".into()],
            html: vec!["converters/defuddle.sh".into()],
            timeout_secs: 3600,
        }
    }
}

impl Default for Network {
    fn default() -> Self {
        Network {
            enabled: true,
            timeout_secs: 60,
            unpaywall_email: None,
        }
    }
}

impl Default for Tools {
    fn default() -> Self {
        Tools {
            monolith: "monolith".into(),
        }
    }
}

impl Config {
    pub fn load(root: &Path) -> Result<Config> {
        let path = root.join(CONFIG_FILE);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| err!(Config, "reading {}: {e}", path.display()))?;
        toml::from_str(&text).map_err(|e| err!(Config, "{}: {e}", path.display()))
    }
}
