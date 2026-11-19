//! Small file, text and process helpers.

use crate::error::Result;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Write a file atomically: write a sibling temp file, fsync, rename into place.
pub fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.tmp{}", std::process::id()));
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| err!(Io, "writing {}: {e}", path.display()))
}

pub fn sha256(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

/// UTC timestamp, second precision: `2026-11-15T10:12:00Z`.
pub fn now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Modification time in nanoseconds since the epoch (0 if missing).
pub fn mtime(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos())
}

/// Make a string safe as a file name: `[A-Za-z0-9._-]`, no leading dot, at most 100 bytes.
pub fn safe_file_name(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let out = out.trim_start_matches('.');
    match out.len() {
        0 => "file".into(),
        n if n > 100 => out[n - 100..].into(),
        _ => out.into(),
    }
}

/// The longest prefix of `s` that is at most `n` bytes and ends on a char boundary.
pub fn head(s: &str, n: usize) -> &str {
    let mut n = n.min(s.len());
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

/// The last `n` bytes of `s` (on a char boundary), prefixed with `…` when cut.
pub fn tail(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.into();
    }
    let mut start = s.len() - n;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &s[start..])
}

pub fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

pub fn is_pdf(data: &[u8]) -> bool {
    data[..data.len().min(1024)]
        .windows(5)
        .any(|w| w == b"%PDF-")
}

pub fn looks_html(data: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&data[..data.len().min(4096)]).to_lowercase();
    head.contains("<html") || head.contains("<!doctype html") || head.contains("<head")
}

/// Decode `%XX` escapes; anything else is kept as is.
pub fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |j: usize| b.get(j).and_then(|c| (*c as char).to_digit(16));
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, _, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// Whether `rel` names something inside a folder: a non-empty relative path with no `..`, `.`
/// or root. Paths from meta.toml, `set cover` and web requests are checked with this.
pub fn is_inside(rel: impl AsRef<Path>) -> bool {
    let mut parts = rel.as_ref().components().peekable();
    parts.peek().is_some() && parts.all(|c| matches!(c, std::path::Component::Normal(_)))
}

pub fn is_http(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://")
}

/// Where to run a configured command from: `~/x` expands to $HOME, a relative path with a
/// `/` is relative to the library root, a bare name is left for PATH lookup.
pub fn command_path(root: &Path, cmd: &str) -> PathBuf {
    if let (Some(rest), Some(home)) = (cmd.strip_prefix("~/"), std::env::var_os("HOME")) {
        return PathBuf::from(home).join(rest);
    }
    if cmd.contains('/') {
        root.join(cmd) // a no-op join for absolute paths
    } else {
        PathBuf::from(cmd)
    }
}

/// Find an executable: an explicit path must exist; a bare name is looked up on PATH.
pub fn which(cmd: &Path) -> Option<PathBuf> {
    if cmd.components().count() > 1 {
        return cmd.is_file().then(|| cmd.to_path_buf());
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(cmd))
        .find(|p| p.is_file())
}
