//! Conversion jobs: run external converters, post-process their markdown, install results.

use crate::config::resolve_command;
use crate::error::{Error, Result};
use crate::fsutil::{atomic_write, now_rfc3339, safe_file_name};
use crate::library::{Library, CONTENT_FILE};
use crate::meta::{ConvStatus, Meta, Role};
use crate::outline::body_start;
use crate::resolve::Http;
use regex::Regex;
use serde::Serialize;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// One way to produce content.md for an item.
#[derive(Debug, Clone)]
pub struct Plan {
    pub converter: String,
    pub command: Vec<String>,
    /// Item-relative input path.
    pub input: String,
    /// Base URL for resolving relative image links.
    pub base_url: Option<String>,
}

/// Conversion candidates in preference order: structured source first, then the primary original.
pub fn plans(lib: &Library, meta: &Meta) -> Vec<Plan> {
    let c = &lib.config.converters;
    let mut out = Vec::new();
    for f in meta.stacks.files.iter().filter(|f| f.role == Role::Source) {
        if f.path.ends_with(".html") {
            let arxiv = f.label.as_deref() == Some("arxiv-html") || f.path.contains("arxiv");
            out.push(Plan {
                converter: if arxiv {
                    "arxiv-html".into()
                } else {
                    "html".into()
                },
                command: if arxiv {
                    c.arxiv_html.clone()
                } else {
                    c.html.clone()
                },
                input: f.path.clone(),
                base_url: f.source.clone(),
            });
        }
    }
    if let Some(f) = meta.primary_file() {
        let (name, cmd) = if f.path.ends_with(".pdf") {
            ("pdf", c.pdf.clone())
        } else {
            ("html", c.html.clone())
        };
        out.push(Plan {
            converter: name.into(),
            command: cmd,
            input: f.path.clone(),
            base_url: f.source.clone().filter(|s| s.starts_with("http")),
        });
    }
    out.retain(|p| !p.command.is_empty());
    out
}

#[derive(Debug, Serialize)]
pub struct ConvertOutcome {
    pub id: String,
    pub converter: String,
    pub from: String,
    pub images: usize,
    pub tokens: usize,
}

fn set_status(lib: &mut Library, key: &str, f: impl FnOnce(&mut Meta)) -> Result<()> {
    let mut m = lib.load(key)?;
    f(&mut m);
    lib.save(&m)
}

/// Convert one item, trying each plan in order. Updates meta.toml's [stacks.conversion].
pub fn convert_item(
    lib: &mut Library,
    key: &str,
    log: &mut dyn FnMut(&str),
) -> Result<ConvertOutcome> {
    let meta = lib.load(key)?;
    let plans = plans(lib, &meta);
    if plans.is_empty() {
        set_status(lib, key, |m| {
            m.stacks.conversion.status = ConvStatus::None;
            m.stacks.conversion.error =
                Some("nothing to convert (no original or source file)".into());
        })?;
        return Err(Error::converter(format!(
            "{key}: nothing to convert (attach a PDF with `stacks attach`)"
        )));
    }
    set_status(lib, key, |m| {
        m.stacks.conversion.status = ConvStatus::Running;
        m.stacks.conversion.error = None;
    })?;
    let mut errors = Vec::new();
    for plan in &plans {
        log(&format!(
            "{key}: converting {} with {}",
            plan.input, plan.converter
        ));
        match run_plan(lib, key, plan) {
            Ok(outcome) => {
                let (from, conv) = (plan.input.clone(), plan.converter.clone());
                set_status(lib, key, |m| {
                    m.stacks.conversion.status = ConvStatus::Done;
                    m.stacks.conversion.from = Some(from);
                    m.stacks.conversion.converter = Some(conv);
                    m.stacks.conversion.at = Some(now_rfc3339());
                    m.stacks.conversion.error = None;
                })?;
                return Ok(outcome);
            }
            Err(e) => {
                log(&format!(
                    "{key}: {} failed: {}",
                    plan.converter,
                    first_line(&e.message)
                ));
                errors.push(format!("{}: {}", plan.converter, e.message));
            }
        }
    }
    // Web pages / posts whose body couldn't be extracted (JS shells): keep what the page
    // metadata says (for posts that is usually the full text).
    if meta.stacks.kind != crate::meta::Kind::Paper {
        if let Some(text) = meta.abstract_.as_deref().filter(|t| !t.trim().is_empty()) {
            log(&format!("{key}: falling back to page metadata"));
            let body = format!(
                "# {}\n\n{text}\n\n> Extracted from page metadata only; the page body could not be \
                 converted. Save the page from a browser and `stacks attach {key} <file> --primary` \
                 for the full content.\n",
                meta.title
            );
            let plan = Plan {
                converter: "page-meta".into(),
                command: vec![],
                input: meta
                    .primary_file()
                    .map(|f| f.path.clone())
                    .unwrap_or_default(),
                base_url: None,
            };
            let content = format!("{}{body}", frontmatter(&meta, &plan));
            atomic_write(&lib.content_path(key), content.as_bytes())?;
            set_status(lib, key, |m| {
                m.stacks.conversion.status = ConvStatus::Done;
                m.stacks.conversion.from = Some(plan.input.clone());
                m.stacks.conversion.converter = Some("page-meta".into());
                m.stacks.conversion.at = Some(now_rfc3339());
                m.stacks.conversion.error = None;
            })?;
            return Ok(ConvertOutcome {
                id: key.into(),
                converter: "page-meta".into(),
                from: plan.input,
                images: 0,
                tokens: crate::outline::estimate_tokens(&content),
            });
        }
    }
    let msg = errors.join("\n---\n");
    let stored = msg.clone();
    set_status(lib, key, |m| {
        m.stacks.conversion.status = ConvStatus::Failed;
        m.stacks.conversion.error = Some(truncate_tail(&stored, 2000));
        m.stacks.conversion.at = Some(now_rfc3339());
    })?;
    Err(Error::converter(format!("{key}: conversion failed\n{msg}")))
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

fn truncate_tail(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut start = s.len() - n;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &s[start..])
}

fn run_plan(lib: &mut Library, key: &str, plan: &Plan) -> Result<ConvertOutcome> {
    let item_dir = lib.item_dir(key);
    let input = item_dir.join(&plan.input);
    if !input.is_file() {
        return Err(Error::converter(format!("input {} is missing", plan.input)));
    }
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%f");
    let work = lib.tmp_dir().join(format!("conv-{key}-{stamp}"));
    let out_dir = work.join("out");
    std::fs::create_dir_all(&out_dir)?;
    let log_path = lib
        .state_dir()
        .join("logs")
        .join(format!("{key}.{}.log", plan.converter));

    let result = (|| -> Result<ConvertOutcome> {
        let input = if plan.converter == "arxiv-html" {
            let html = std::fs::read_to_string(&input)?;
            let pre = work.join("input.html");
            std::fs::write(&pre, preprocess_arxiv_html(&html))?;
            pre
        } else {
            input.clone()
        };
        run_command(lib, plan, &input, &out_dir, &log_path)?;
        let raw = std::fs::read_to_string(out_dir.join(CONTENT_FILE)).map_err(|_| {
            Error::converter(format!(
                "converter wrote no {CONTENT_FILE}; see {}",
                log_path.display()
            ))
        })?;
        if raw.trim().is_empty() {
            return Err(Error::converter("converter produced empty markdown"));
        }
        let meta = lib.load(key)?;
        let final_dir = work.join("final");
        std::fs::create_dir_all(final_dir.join("images"))?;
        let http = Http::new(&lib.config)?;
        let (body, images) = localize_images(
            &raw,
            &out_dir,
            &final_dir.join("images"),
            plan.base_url.as_deref(),
            &http,
        );
        let body = body[body_start(&body)..].trim_start();
        // Some extractors drop the document title; restore it so the outline has a root.
        let has_h1 = body.lines().any(|l| l.starts_with("# "));
        let title = if has_h1 || meta.title.is_empty() {
            String::new()
        } else {
            format!("# {}\n\n", meta.title)
        };
        let content = format!("{}{title}{body}", frontmatter(&meta, plan));

        // Install: images first, then content.md.
        let img_dst = item_dir.join("images");
        if img_dst.exists() {
            std::fs::remove_dir_all(&img_dst)?;
        }
        if images > 0 {
            std::fs::rename(final_dir.join("images"), &img_dst)?;
        }
        atomic_write(&item_dir.join(CONTENT_FILE), content.as_bytes())?;
        Ok(ConvertOutcome {
            id: key.into(),
            converter: plan.converter.clone(),
            from: plan.input.clone(),
            images,
            tokens: crate::outline::estimate_tokens(&content),
        })
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

fn run_command(
    lib: &Library,
    plan: &Plan,
    input: &Path,
    out_dir: &Path,
    log_path: &Path,
) -> Result<()> {
    let program = resolve_command(&lib.root, &plan.command[0]);
    let log = std::fs::File::create(log_path)?;
    let mut cmd = Command::new(&program);
    cmd.args(&plan.command[1..])
        .arg(input)
        .arg(out_dir)
        .current_dir(&lib.root)
        .env("STACKS_LIBRARY", &lib.root)
        .env("STACKS_CONVERTER", &plan.converter)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    if let Some(b) = &plan.base_url {
        cmd.env("STACKS_SOURCE_URL", b);
    }
    let mut child = cmd.spawn().map_err(|e| {
        Error::converter(format!(
            "can't run {} ({}): {e}",
            plan.command[0],
            program.display()
        ))
    })?;
    let timeout = Duration::from_secs(lib.config.converters.timeout_secs.max(1));
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::converter(format!(
                "timed out after {}s; log: {}",
                timeout.as_secs(),
                log_path.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    if !status.success() {
        let mut tail = String::new();
        if let Ok(mut f) = std::fs::File::open(log_path) {
            let _ = f.read_to_string(&mut tail);
        }
        return Err(Error::converter(format!(
            "{} exited with {status}; log: {}\n{}",
            plan.command[0],
            log_path.display(),
            truncate_tail(tail.trim(), 1500)
        )));
    }
    Ok(())
}

/// Make LaTeXML (arXiv) HTML friendlier to generic HTML->markdown extractors:
/// figures embedded as <object data=...> become <img>, math inside headings becomes $tex$,
/// links inside headings are unwrapped (extractors drop them with their text),
/// and the abstract heading (h6) is promoted to h2.
pub fn preprocess_arxiv_html(html: &str) -> String {
    let object = Regex::new(r#"(?s)<object\b([^>]*)>(.*?)</object>"#).unwrap();
    let attr = |tag: &str, name: &str| -> Option<String> {
        let re = Regex::new(&format!(r#"\b{name}\s*=\s*"([^"]*)""#)).unwrap();
        re.captures(tag).map(|c| c[1].to_string())
    };
    let html = object.replace_all(html, |c: &regex::Captures| {
        let attrs = &c[1];
        let is_image = attr(attrs, "type")
            .map(|t| t.starts_with("image/"))
            .unwrap_or(false)
            || attrs.contains("ltx_graphics");
        match (is_image, attr(attrs, "data")) {
            (true, Some(src)) => format!(r#"<img src="{src}" alt="">"#),
            _ => c[0].to_string(),
        }
    });
    let heading = Regex::new(r#"(?s)<h([1-6])\b([^>]*)>(.*?)</h([1-6])>"#).unwrap();
    let anchor = Regex::new(r#"</?a\b[^>]*>"#).unwrap();
    let math = Regex::new(r#"(?s)<math\b[^>]*?\balttext="([^"]*)"[^>]*>.*?</math>"#).unwrap();
    let html = heading.replace_all(&html, |c: &regex::Captures| {
        let inner = math.replace_all(&c[3], |m: &regex::Captures| format!("${}$", &m[1]));
        let inner = anchor.replace_all(&inner, "");
        let (open, close) = if c[2].contains("ltx_title_abstract") {
            ("2", "2")
        } else {
            (&c[1], &c[4])
        };
        format!("<h{open}{}>{inner}</h{close}>", &c[2])
    });
    html.into_owned()
}

#[derive(Serialize)]
struct Front<'a> {
    id: &'a str,
    title: &'a str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    authors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    year: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    doi: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<&'a str>,
    source: &'a str,
    converter: &'a str,
    converted: String,
}

/// TOML frontmatter so content.md is self-describing when read on its own.
fn frontmatter(meta: &Meta, plan: &Plan) -> String {
    let f = Front {
        id: &meta.stacks.id,
        title: &meta.title,
        authors: meta.author.iter().map(|a| a.display()).collect(),
        year: meta.year(),
        doi: meta.doi.as_deref(),
        url: meta.url.as_deref(),
        source: &plan.input,
        converter: &plan.converter,
        converted: now_rfc3339(),
    };
    let body = toml::to_string(&f).unwrap_or_default();
    format!("+++\n{body}+++\n\n")
}

/// Copy/download every image the markdown references into `images_dir` and rewrite links
/// to `images/<name>`. Returns (rewritten markdown, number of images stored).
pub fn localize_images(
    md: &str,
    out_dir: &Path,
    images_dir: &Path,
    base_url: Option<&str>,
    http: &Http,
) -> (String, usize) {
    let md_img = Regex::new(r#"!\[([^\]]*)\]\(\s*<?([^)\s>]+)>?(\s+"[^"]*")?\s*\)"#).unwrap();
    let html_img = Regex::new(r#"(<img\b[^>]*?\bsrc\s*=\s*["'])([^"']+)(["'])"#).unwrap();
    let mut done: HashMap<String, Option<String>> = HashMap::new();
    let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut stored = 0usize;

    let mut fetch = |target: &str| -> Option<String> {
        if let Some(r) = done.get(target) {
            return r.clone();
        }
        let r = store_image(target, out_dir, images_dir, base_url, http, &mut used);
        if r.is_some() {
            stored += 1;
        }
        done.insert(target.to_string(), r.clone());
        r
    };

    let pass1 = md_img
        .replace_all(md, |c: &regex::Captures| {
            let alt = &c[1];
            let target = &c[2];
            let title = c.get(3).map(|m| m.as_str()).unwrap_or("");
            match fetch(target) {
                Some(name) => format!("![{alt}](images/{name}{title})"),
                None => c[0].to_string(),
            }
        })
        .to_string();
    let pass2 = html_img
        .replace_all(&pass1, |c: &regex::Captures| match fetch(&c[2]) {
            Some(name) => format!("{}images/{name}{}", &c[1], &c[3]),
            None => c[0].to_string(),
        })
        .to_string();
    // Inline images the patterns above missed (e.g. alt text containing brackets).
    let data_uri =
        Regex::new(r#"data:image/[A-Za-z0-9.+-]+(?:;[A-Za-z0-9=.+-]+)*,[A-Za-z0-9+/=%._~-]+"#)
            .unwrap();
    let pass3 = data_uri
        .replace_all(&pass2, |c: &regex::Captures| match fetch(&c[0]) {
            Some(name) => format!("images/{name}"),
            None => c[0].to_string(),
        })
        .to_string();
    (pass3, stored)
}

fn store_image(
    target: &str,
    out_dir: &Path,
    images_dir: &Path,
    base_url: Option<&str>,
    http: &Http,
    used: &mut std::collections::HashSet<String>,
) -> Option<String> {
    let name_from = |s: &str| -> String {
        let last = s
            .split(['?', '#'])
            .next()
            .unwrap_or(s)
            .rsplit('/')
            .next()
            .unwrap_or("image");
        safe_file_name(last)
    };
    let mut pick_name = |base: String| -> String {
        let mut n = base.clone();
        let mut i = 2;
        while used.contains(&n) {
            let p = Path::new(&base);
            let stem = p
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let ext = p
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default();
            n = format!("{stem}-{i}{ext}");
            i += 1;
        }
        used.insert(n.clone());
        n
    };

    if target.starts_with("data:") {
        // Snapshots (monolith, SingleFile) inline images as data: URIs; store them as files
        // so content.md stays small.
        let (mime, bytes) = decode_data_uri(target)?;
        let ext = match mime.as_str() {
            "image/jpeg" => "jpg",
            "image/svg+xml" => "svg",
            m => m.strip_prefix("image/")?,
        };
        let sha = crate::fsutil::sha256_bytes(&bytes);
        let name = pick_name(format!("inline-{}.{}", &sha[..12], safe_file_name(ext)));
        std::fs::write(images_dir.join(&name), bytes).ok()?;
        return Some(name);
    }
    let is_remote =
        target.starts_with("http://") || target.starts_with("https://") || target.starts_with("//");
    if !is_remote {
        let local: PathBuf = out_dir.join(target.trim_start_matches("./"));
        let local = if local.is_file() {
            Some(local)
        } else {
            // percent-decoded fallback
            let dec = target.replace("%20", " ");
            let p = out_dir.join(dec.trim_start_matches("./"));
            p.is_file().then_some(p)
        };
        if let Some(src) = local {
            if !src.starts_with(out_dir) {
                return None;
            }
            let name = pick_name(name_from(target));
            std::fs::copy(&src, images_dir.join(&name)).ok()?;
            return Some(name);
        }
    }
    // Remote (absolute, protocol-relative, or relative to the source page).
    let url = if target.starts_with("//") {
        format!("https:{target}")
    } else if is_remote {
        target.to_string()
    } else {
        let base = reqwest::Url::parse(base_url?).ok()?;
        base.join(target).ok()?.to_string()
    };
    let (_, ctype, body) = http.fetch(&url, Some("image/*")).ok()?;
    if !ctype.starts_with("image/") && !looks_like_image(&body) {
        return None;
    }
    let mut name = name_from(&url);
    if Path::new(&name).extension().is_none() {
        let ext = ctype
            .strip_prefix("image/")
            .map(|e| e.split(['+', ';']).next().unwrap_or("img"))
            .unwrap_or("img");
        name = format!("{name}.{ext}");
    }
    let name = pick_name(name);
    std::fs::write(images_dir.join(&name), body).ok()?;
    Some(name)
}

/// Decode `data:<mime>[;base64],<data>` into (mime, bytes).
fn decode_data_uri(s: &str) -> Option<(String, Vec<u8>)> {
    use base64::Engine;
    let rest = s.strip_prefix("data:")?;
    let (head, data) = rest.split_once(',')?;
    let mut parts = head.split(';');
    let mime = parts.next().unwrap_or("").trim().to_lowercase();
    let b64 = head.split(';').any(|p| p.trim() == "base64");
    let bytes = if b64 {
        let clean: String = data.chars().filter(|c| !c.is_whitespace()).collect();
        base64::engine::general_purpose::STANDARD
            .decode(clean.trim_end_matches('='))
            .or_else(|_| {
                base64::engine::general_purpose::STANDARD_NO_PAD.decode(clean.trim_end_matches('='))
            })
            .ok()?
    } else {
        percent_decode(data)
    };
    (!bytes.is_empty()).then_some((mime, bytes))
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

fn looks_like_image(b: &[u8]) -> bool {
    b.starts_with(b"\x89PNG")
        || b.starts_with(b"\xff\xd8")
        || b.starts_with(b"GIF8")
        || b.starts_with(b"RIFF")
        || b.starts_with(b"<svg")
        || b.starts_with(b"<?xml")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_local_images() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir_all(out.join("images")).unwrap();
        std::fs::write(out.join("images/a.jpg"), b"\xff\xd8xx").unwrap();
        let imgs = dir.path().join("final");
        std::fs::create_dir_all(&imgs).unwrap();
        let cfg = crate::config::Config {
            network: crate::config::Network {
                enabled: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let http = Http::new(&cfg).unwrap();
        let (md, n) = localize_images(
            "x ![](images/a.jpg) y ![f](missing.png)",
            &out,
            &imgs,
            None,
            &http,
        );
        assert_eq!(n, 1);
        assert_eq!(md, "x ![](images/a.jpg) y ![f](missing.png)");
        assert!(imgs.join("a.jpg").is_file());
    }
}
