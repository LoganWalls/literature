//! The Chrome button (`extension/`), carried inside the binary so `stacks extension` can put it
//! in a folder that does not depend on a source checkout.
//!
//! Chrome gives a command no way to load an extension by itself (branded builds ignore
//! `--load-extension` since Chrome 137), so the command prepares everything up to the last
//! step: the user turns on "Developer mode" once and drags the folder onto the page.

use crate::error::Result;
use crate::util::atomic_write;
use serde::Serialize;
use std::ffi::OsStr;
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

#[derive(Serialize)]
pub struct Installed {
    pub dir: PathBuf,
    /// Whether Chrome's extensions page was opened.
    pub opened: bool,
    pub next: String,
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

/// Write the extension's files into `dir`. Files of ours are replaced; anything else in the
/// folder is left alone. Returns the folder's full path.
pub fn write(dir: &Path) -> Result<PathBuf> {
    for (name, body) in FILES {
        atomic_write(&dir.join(name), body)?;
    }
    Ok(dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf()))
}

/// Write the extension into `dir` and, if `open`, bring up Chrome's extensions page (and on
/// macOS select the folder in Finder), so the one manual step is a drag.
pub fn install(dir: &Path, open: bool) -> Result<Installed> {
    let dir = write(dir)?;
    let next = format!(
        "In Chrome, open chrome://extensions, turn on \"Developer mode\" and drag the folder {} \
         onto the page (or click \"Load unpacked\" and choose it). If Stacks is already listed, \
         click its reload arrow instead. Keep `stacks serve` running.",
        dir.display()
    );
    Ok(Installed {
        opened: open && open_chrome(&dir),
        dir,
        next,
    })
}

fn open_chrome(dir: &Path) -> bool {
    let run = |program: &str, args: &[&OsStr]| {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // `open` returns at once; a browser started directly keeps running, so don't wait.
        match program {
            "open" => cmd.status().is_ok_and(|s| s.success()),
            _ => cmd.spawn().is_ok(),
        }
    };
    let page = OsStr::new("chrome://extensions");
    if cfg!(target_os = "macos") {
        let opened = run("open", &["-a".as_ref(), "Google Chrome".as_ref(), page]);
        if opened {
            run("open", &["-R".as_ref(), dir.as_os_str()]); // select the folder, ready to drag
        }
        opened
    } else {
        run("google-chrome", &[page]) || run("chromium", &[page])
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
    fn write_replaces_ours_and_keeps_the_rest() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("ext");
        write(&dir).unwrap();
        assert!(dir.join("icons/icon128.png").is_file());
        std::fs::write(dir.join("popup.js"), "old").unwrap();
        std::fs::write(dir.join("mine.txt"), "keep").unwrap();
        write(&dir).unwrap();
        assert_eq!(std::fs::read(dir.join("popup.js")).unwrap(), FILES[5].1);
        assert!(dir.join("mine.txt").is_file());
        let manifest = std::str::from_utf8(FILES[0].1).unwrap();
        let version = format!("\"version\": \"{}\"", env!("CARGO_PKG_VERSION"));
        assert!(
            manifest.contains(&version),
            "the manifest's version follows Cargo.toml"
        );
    }
}
