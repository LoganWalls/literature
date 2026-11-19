//! The Chrome button (`extension/`), carried inside the binary so `stacks extension` can put it
//! in a folder that does not depend on a source checkout.
//!
//! Chrome gives a command no way to load an extension by itself (branded builds ignore
//! `--load-extension` since Chrome 137), so the command prepares everything up to the last
//! step: the user turns on "Developer mode" once and drags the folder onto the page.

use crate::error::Result;
use crate::util::atomic_write;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

macro_rules! file {
    ($name:literal) => {
        (
            $name,
            include_bytes!(concat!("../extension/", $name)).as_slice(),
        )
    };
}

const FILES: [(&str, &[u8]); 10] = [
    file!("manifest.json"),
    file!("api.js"),
    file!("background.js"),
    file!("popup.html"),
    file!("popup.css"),
    file!("popup.js"),
    file!("icons/icon16.png"),
    file!("icons/icon32.png"),
    file!("icons/icon48.png"),
    file!("icons/icon128.png"),
];

/// Chromium-based browsers `stacks extension` knows how to open, in order of preference.
const BROWSERS: [&str; 6] = [
    "Google Chrome",
    "Chromium",
    "Brave Browser",
    "Microsoft Edge",
    "Vivaldi",
    "Arc",
];

#[derive(Serialize)]
pub struct Installed {
    pub dir: PathBuf,
    pub version: String,
    /// The folder already held an older or different copy, which was replaced.
    pub updated: bool,
    /// The folder already held exactly these files.
    pub unchanged: bool,
    /// The browser whose extensions page was opened, if any.
    pub opened: Option<String>,
    pub next: Vec<String>,
}

/// Where the extension goes unless the user says otherwise: a per-user folder that stays put,
/// so Chrome keeps finding it (and keeps the same extension id) across upgrades.
pub fn default_dir() -> PathBuf {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let data = if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/share"))
    };
    data.join("stacks/extension")
}

fn version() -> String {
    serde_json::from_slice::<serde_json::Value>(FILES[0].1)
        .ok()
        .and_then(|m| m["version"].as_str().map(str::to_string))
        .unwrap_or_default()
}

/// Write the extension's files into `dir`. Files of ours are replaced; anything else in the
/// folder is left alone.
pub fn write(dir: &Path) -> Result<Installed> {
    let existed = dir.join("manifest.json").is_file();
    let mut changed = false;
    for (name, body) in FILES {
        let path = dir.join(name);
        if std::fs::read(&path).is_ok_and(|old| old == body) {
            continue;
        }
        atomic_write(&path, body)?;
        changed = true;
    }
    let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    Ok(Installed {
        dir,
        version: version(),
        updated: existed && changed,
        unchanged: existed && !changed,
        opened: None,
        next: Vec::new(),
    })
}

/// Write the extension into `dir` and, unless `open` is false, bring up the browser's
/// extensions page and show the folder, so the one manual step is a drag.
pub fn install(dir: &Path, browser: Option<&str>, open: bool) -> Result<Installed> {
    let mut out = write(dir)?;
    if open {
        out.opened = open_browser(&out.dir, browser);
    }
    let page = match &out.opened {
        Some(b) => format!("On the extensions page that opened in {b}"),
        None => "Open chrome://extensions in Chrome and, on that page".to_string(),
    };
    out.next = if out.updated {
        vec![format!(
            "{page}, click the reload arrow on the Stacks card. If there is no Stacks card, turn on \"Developer mode\" and drag the folder {} onto the page.",
            out.dir.display()
        )]
    } else if out.unchanged {
        vec![format!(
            "Nothing changed. If Chrome does not show the Stacks button: {}, turn on \"Developer mode\" and drag the folder {} onto the page.",
            lower_first(&page),
            out.dir.display()
        )]
    } else {
        vec![
            format!("{page}, turn on \"Developer mode\" (top right)."),
            format!(
                "Drag the folder {} onto that page (or click \"Load unpacked\" and choose it).",
                out.dir.display()
            ),
            "Pin the Stacks button from the puzzle-piece menu, and keep `stacks serve` running."
                .to_string(),
        ]
    };
    Ok(out)
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_lowercase().chain(c).collect())
        .unwrap_or_default()
}

fn quiet(cmd: &mut Command) -> bool {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Open `chrome://extensions` and show `dir` in the file manager; the browser that opened.
#[cfg(target_os = "macos")]
fn open_browser(dir: &Path, wanted: Option<&str>) -> Option<String> {
    let installed = |app: &str| {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        [PathBuf::from("/Applications"), home.join("Applications")]
            .iter()
            .any(|d| d.join(format!("{app}.app")).is_dir())
    };
    let app = match wanted {
        Some(w) => w.to_string(),
        None => BROWSERS.iter().find(|b| installed(b))?.to_string(),
    };
    if !quiet(Command::new("open").args(["-a", &app, "chrome://extensions"])) {
        return None;
    }
    // Select the folder in Finder, ready to drag.
    quiet(Command::new("open").arg("-R").arg(dir));
    Some(app)
}

#[cfg(not(target_os = "macos"))]
fn open_browser(_dir: &Path, wanted: Option<&str>) -> Option<String> {
    const COMMANDS: [&str; 5] = [
        "google-chrome",
        "google-chrome-stable",
        "chromium",
        "chromium-browser",
        "brave-browser",
    ];
    let _ = BROWSERS;
    let spawn = |bin: &str| {
        Command::new(bin)
            .arg("chrome://extensions")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    };
    match wanted {
        Some(w) => spawn(w).then(|| w.to_string()),
        None => COMMANDS.iter().find(|b| spawn(b)).map(|b| (*b).to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embeds_every_file_the_manifest_and_pages_name() {
        let names: Vec<&str> = FILES.iter().map(|(n, _)| *n).collect();
        let manifest = std::str::from_utf8(FILES[0].1).unwrap();
        let popup = std::str::from_utf8(FILES[3].1).unwrap();
        let named = re!(r#""((?:icons/)?[\w.-]+\.(?:png|js|html|css))""#);
        for text in [manifest, popup] {
            for m in named.captures_iter(text) {
                assert!(names.contains(&&m[1]), "{} is not embedded", &m[1]);
            }
        }
        // Every file in extension/ that the browser loads is in FILES.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("extension");
        for dir in [root.clone(), root.join("icons")] {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let rel = path
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .to_string();
                if path.is_file() && !rel.ends_with(".svg") && !rel.starts_with('.') {
                    assert!(names.contains(&rel.as_str()), "{rel} is not embedded");
                }
            }
        }
    }

    #[test]
    fn write_reports_new_unchanged_and_updated() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("ext");
        let first = write(&dir).unwrap();
        assert!(!first.updated && !first.unchanged);
        assert_eq!(first.version, env!("CARGO_PKG_VERSION"));
        assert!(dir.join("icons/icon128.png").is_file());

        let again = write(&dir).unwrap();
        assert!(again.unchanged && !again.updated);

        std::fs::write(dir.join("popup.js"), "old").unwrap();
        std::fs::write(dir.join("mine.txt"), "keep").unwrap();
        let third = write(&dir).unwrap();
        assert!(third.updated && !third.unchanged);
        assert_eq!(std::fs::read(dir.join("popup.js")).unwrap(), FILES[5].1);
        assert!(dir.join("mine.txt").is_file());
    }
}
