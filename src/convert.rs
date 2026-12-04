//! Converting an item to `content.md`: run an external converter, then post-process its
//! markdown (local images, title, frontmatter) and install it in the item folder.
//!
//! Converter contract: `<command...> <input-file> <out-dir>` writes `<out-dir>/content.md`
//! (plus any images it references) and exits 0.

use crate::error::Result;
use crate::library::{Library, CONTENT};
use crate::meta::{Conversion, Kind, Meta, Role, Status};
use crate::remote::Http;
use crate::util::{atomic_write, command_path, first_line, now, safe_file_name, sha256, tail};
use regex::Captures;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// One way to produce content.md.
#[derive(Debug, Clone)]
pub struct Plan {
    /// "arxiv-html", "html" or "pdf".
    pub converter: &'static str,
    /// Item-relative input file.
    pub input: String,
    /// Base for relative image links.
    pub base_url: Option<String>,
    /// Fewer words than this means the input was not the full text (0: no minimum).
    pub min_words: usize,
}

/// A paper page kept as its full text, converted before the PDF.
pub const FULLTEXT_LABEL: &str = "fulltext-html";

/// Conversion candidates, best first: structured sources (arXiv HTML, a paper's full-text
/// page), then the primary.
pub fn plans(meta: &Meta) -> Vec<Plan> {
    let sources = meta
        .stacks
        .files
        .iter()
        .filter(|f| f.role == Role::Source && f.path.ends_with(".html"));
    let mut plans: Vec<Plan> = sources
        .map(|f| Plan {
            converter: if f.label.as_deref() == Some("arxiv-html") {
                "arxiv-html"
            } else {
                "html"
            },
            input: f.path.clone(),
            base_url: f.source.clone(),
            min_words: if f.label.as_deref() == Some(FULLTEXT_LABEL) {
                1500
            } else {
                0
            },
        })
        .collect();
    if let Some(f) = meta.primary() {
        plans.push(Plan {
            converter: if f.path.ends_with(".pdf") {
                "pdf"
            } else {
                "html"
            },
            input: f.path.clone(),
            base_url: f.source.clone().filter(|s| crate::util::is_http(s)),
            min_words: 0,
        });
    }
    plans
}

/// Convert an item, trying each plan in order. Returns the resulting conversion record
/// (`done` or `failed`); the caller stores it.
pub fn convert_item(lib: &Library, key: &str) -> Result<Conversion> {
    let meta = lib.load(key)?;
    let mut errors = Vec::new();
    for plan in plans(&meta) {
        log(&format!(
            "{key}: converting {} with {}",
            plan.input, plan.converter
        ));
        match run_plan(lib, &meta, &plan) {
            Ok(()) => return Ok(done(plan.converter, plan.input)),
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
    // Web pages whose body can't be extracted (JS shells): keep what the page metadata
    // says, which for social posts is usually the whole text.
    let fallback = meta.abstract_.as_deref().filter(|t| !t.trim().is_empty());
    if let (true, Some(text)) = (meta.stacks.kind != Kind::Paper, fallback) {
        log(&format!("{key}: falling back to page metadata"));
        let from = meta.primary().map(|f| f.path.clone()).unwrap_or_default();
        let content = format!(
            "{}# {}\n\n{text}\n\n> Extracted from page metadata only; the page body could not be converted. \
             Save the page from a browser and `stacks attach {key} <file> --primary` for the full content.\n",
            frontmatter(&meta, "page-meta", &from),
            meta.title,
        );
        atomic_write(&lib.path(key, CONTENT), content.as_bytes())?;
        return Ok(done("page-meta", from));
    }
    if errors.is_empty() {
        errors.push("nothing to convert (no original or source file)".into());
    }
    Ok(Conversion {
        status: Status::Failed,
        at: Some(now()),
        error: Some(tail(&errors.join("\n---\n"), 2000)),
        ..Conversion::default()
    })
}

pub fn log(msg: &str) {
    eprintln!("[{}] {msg}", now());
}

fn done(converter: &str, from: String) -> Conversion {
    Conversion {
        status: Status::Done,
        converter: Some(converter.into()),
        from: Some(from),
        at: Some(now()),
        error: None,
    }
}

fn run_plan(lib: &Library, meta: &Meta, plan: &Plan) -> Result<()> {
    let item = lib.dir(&meta.key);
    let input = item.join(&plan.input);
    if !input.is_file() {
        return Err(err!(Converter, "input {} is missing", plan.input));
    }
    let nanos = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default();
    let work = lib.state("tmp").join(format!("conv-{}-{nanos}", meta.key));
    let result = (|| {
        let (out, images) = (work.join("out"), work.join("images"));
        std::fs::create_dir_all(&out)?;
        std::fs::create_dir_all(&images)?;
        let input = if plan.converter == "arxiv-html" {
            let cleaned = work.join("input.html");
            std::fs::write(
                &cleaned,
                clean_arxiv_html(&std::fs::read_to_string(&input)?),
            )?;
            cleaned
        } else {
            input
        };
        let log = lib
            .state("logs")
            .join(format!("{}.{}.log", meta.key, plan.converter));
        run_converter(lib, plan, &input, &out, &log)?;

        let raw = std::fs::read_to_string(out.join(CONTENT)).map_err(|_| {
            err!(
                Converter,
                "converter wrote no {CONTENT}; see {}",
                log.display()
            )
        })?;
        if raw.trim().is_empty() {
            return Err(err!(Converter, "converter produced empty markdown"));
        }
        let http = Http::new(&lib.config)?;
        let raw = if plan.converter == "arxiv-html" {
            unescape_heading_math(&raw)
        } else {
            raw
        };
        let (body, stored) = localize_images(&raw, &out, &images, plan.base_url.as_deref(), &http);
        let body = body[crate::outline::body_start(&body)..].trim_start();
        let words = body.split_whitespace().count();
        if words < plan.min_words {
            return Err(err!(
                Converter,
                "{} gave only {words} words; it is probably not the full text",
                plan.input
            ));
        }
        // Some extractors drop the document title; restore it so the outline has a root.
        let has_title = body.lines().any(|l| l.starts_with("# ")) || meta.title.is_empty();
        let title = if has_title {
            String::new()
        } else {
            format!("# {}\n\n", meta.title)
        };
        let content = format!(
            "{}{title}{body}",
            frontmatter(meta, plan.converter, &plan.input)
        );

        if !item.join(crate::library::META).is_file() {
            return Err(err!(NotFound, "{} was removed during conversion", meta.key));
        }
        let installed = item.join("images");
        if installed.exists() {
            std::fs::remove_dir_all(&installed)?;
        }
        if stored > 0 {
            std::fs::rename(&images, &installed)?;
        }
        atomic_write(&item.join(CONTENT), content.as_bytes())
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

fn run_converter(lib: &Library, plan: &Plan, input: &Path, out: &Path, log: &Path) -> Result<()> {
    let c = &lib.config.converters;
    let cmd = if plan.converter == "pdf" {
        &c.pdf
    } else {
        &c.html
    };
    let Some((program, args)) = cmd.split_first() else {
        return Err(err!(
            Converter,
            "no {} converter configured in stacks.toml",
            plan.converter
        ));
    };
    let log_file = std::fs::File::create(log)?;
    let mut command = Command::new(command_path(&lib.root, program));
    command
        .args(args)
        .arg(input)
        .arg(out)
        .current_dir(&lib.root)
        .env("STACKS_LIBRARY", &lib.root)
        .env("STACKS_CONVERTER", plan.converter)
        .stdin(Stdio::null())
        .stdout(log_file.try_clone()?)
        .stderr(log_file);
    if let Some(b) = &plan.base_url {
        command.env("STACKS_SOURCE_URL", b);
    }
    // Its own process group, so a timeout stops everything the converter started.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command
        .spawn()
        .map_err(|e| err!(Converter, "can't run {program}: {e}"))?;
    let timeout = Duration::from_secs(c.timeout_secs.max(1));
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if start.elapsed() > timeout {
            kill_tree(&mut child);
            return Err(err!(
                Converter,
                "timed out after {}s; log: {}",
                timeout.as_secs(),
                log.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    if !status.success() {
        let output = std::fs::read_to_string(log).unwrap_or_default();
        let detail = tail(output.trim(), 1500);
        return Err(err!(
            Converter,
            "{program} exited with {status}; log: {}\n{detail}",
            log.display()
        ));
    }
    Ok(())
}

/// Stop a converter and every process it started (scripts often run the real converter as a
/// child, which `Child::kill` alone would leave running).
fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{}", child.id())])
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
    let _ = child.wait();
}

/// Make LaTeXML (arXiv) HTML friendlier to generic HTML→markdown extractors: figures embedded
/// as `<object>` become `<img>`, math in headings becomes `$tex$`, links in headings are
/// unwrapped (extractors drop them with their text), the abstract heading becomes an h2.
pub fn clean_arxiv_html(html: &str) -> String {
    let html = re!(r"(?s)<object\b([^>]*)>(.*?)</object>").replace_all(html, |c: &Captures| {
        let image = re!(r#"\btype\s*=\s*"image/"#).is_match(&c[1]) || c[1].contains("ltx_graphics");
        match (image, re!(r#"\bdata\s*=\s*"([^"]*)""#).captures(&c[1])) {
            (true, Some(src)) => format!(r#"<img src="{}" alt="">"#, &src[1]),
            _ => c[0].to_string(),
        }
    });
    let math = re!(r#"(?s)<math\b[^>]*?\balttext="([^"]*)"[^>]*>.*?</math>"#);
    let html = re!(r"(?s)<h([1-6])\b([^>]*)>(.*?)</h[1-6]>").replace_all(&html, |c: &Captures| {
        let inner = math.replace_all(&c[3], "$$${1}$$");
        let inner = re!(r"</?a\b[^>]*>").replace_all(&inner, "");
        let level = if c[2].contains("ltx_title_abstract") {
            "2"
        } else {
            &c[1]
        };
        format!("<h{level}{}>{inner}</h{level}>", &c[2])
    });
    span_tables(&simplify_drawn_math(&html))
}

/// LaTeXML writes a tabular inside a box (`\resizebox`, `\parbox`, a minipage) as spans with
/// table classes (`span.ltx_tabular` > `span.ltx_tr` > `span.ltx_td`), which extractors read
/// as running text. Make them real table elements.
fn span_tables(html: &str) -> String {
    let tags = re!(r"<span\b[^>]*>|</span>");
    let class = re!(r#"\bclass="([^"]*)""#);
    let (mut out, mut copied) = (String::new(), 0);
    // What each open span became: a table element's name, or None for a plain span.
    let mut open: Vec<Option<&str>> = Vec::new();
    for m in tags.find_iter(html) {
        let tag = m.as_str();
        let name = if tag == "</span>" {
            open.pop().flatten()
        } else {
            let classes = class
                .captures(tag)
                .map_or("", |c| c.get(1).unwrap().as_str());
            let has = |c: &str| classes.split_whitespace().any(|x| x == c);
            let in_table = open.iter().any(Option::is_some);
            let name = if has("ltx_tabular") {
                Some("table")
            } else if !in_table {
                None
            } else if has("ltx_thead") {
                Some("thead")
            } else if has("ltx_tbody") {
                Some("tbody")
            } else if has("ltx_tfoot") {
                Some("tfoot")
            } else if has("ltx_tr") {
                Some("tr")
            } else if has("ltx_td") {
                Some(if has("ltx_th") { "th" } else { "td" })
            } else {
                None
            };
            open.push(name);
            name
        };
        let Some(name) = name else { continue };
        out += &html[copied..m.start()];
        out += &if tag == "</span>" {
            format!("</{name}>")
        } else {
            format!("<{name}{}", &tag["<span".len()..])
        };
        copied = m.end();
    }
    out + &html[copied..]
}

/// `clean_arxiv_html` writes math in headings as `$tex$` text, which extractors then escape
/// as markdown (`$\\mathcal{V}\_{1}$`); undo that inside the `$…$` of heading lines.
fn unescape_heading_math(md: &str) -> String {
    let heading = re!(r"(?m)^#{1,6} .*$");
    heading
        .replace_all(md, |h: &Captures| {
            re!(r"\$[^$]+\$")
                .replace_all(&h[0], |m: &Captures| {
                    re!(r"\\([!-/:-@\[-`{-~])")
                        .replace_all(&m[0], "$1")
                        .into_owned()
                })
                .into_owned()
        })
        .into_owned()
}

/// LaTeXML turns TikZ drawn inside an equation (such as a labeled brace under a term) into TeX
/// of its own internals (`\pgfpicture`, `\lxSVG@…`) that no typesetter reads, and nests each
/// stacked term as an equation of its own, which extractors then repeat after the equation.
/// Each such equation is rebuilt from its TeX alone, with the stacks read as `\underbrace`;
/// one whose TeX still has a drawing in it afterwards is left as it was.
fn simplify_drawn_math(html: &str) -> String {
    let tags = re!(r"<math\b[^>]*>|</math>");
    let annotation = re!(r#"(?s)<annotation encoding="application/x-tex">(.*?)</annotation>"#);
    let alttext = re!(r#"\balttext="[^"]*""#);
    let (mut out, mut copied, mut depth, mut start) = (String::new(), 0, 0, 0);
    for m in tags.find_iter(html) {
        if m.as_str() != "</math>" {
            if depth == 0 {
                start = m.start();
            }
            depth += 1;
            continue;
        }
        depth -= 1;
        if depth != 0 {
            continue;
        }
        let element = &html[start..m.end()];
        // The outer equation's own TeX is its last annotation; nested ones come first.
        let Some(tex) = annotation
            .captures_iter(element)
            .last()
            .map(|c| c[1].to_string())
        else {
            continue;
        };
        if !tex.contains(r"\pgfpicture") {
            continue;
        }
        let tex = underbraces(&tex);
        if tex.contains(r"\pgfpicture") {
            continue;
        }
        let open = tags.find(element).unwrap().as_str();
        let open = alttext.replace(open, |_: &Captures| format!(r#"alttext="{tex}""#));
        out += &html[copied..start];
        out += &format!(
            r#"{open}<semantics><mrow></mrow><annotation encoding="application/x-tex">{tex}</annotation></semantics></math>"#
        );
        copied = m.end();
    }
    out += &html[copied..];
    out
}

/// `\mathop{\vtop{\hbox{$term$} … \pgfpicture…\endpgfpicture … \hbox{label}}}`, LaTeXML's
/// form of a drawing between a term and its label, becomes `\underbrace{term}_{label}`.
fn underbraces(tex: &str) -> String {
    const START: &str = r"\mathop{\vtop{";
    let (mut out, mut rest) = (String::new(), tex);
    while let Some(i) = rest.find(START) {
        let open = i + r"\mathop".len();
        let Some(end) = group_end(rest, open) else {
            break;
        };
        let body = &rest[open..=end];
        let brace = (|| {
            let pic = body.find(r"\pgfpicture")?;
            let a = body[..pic].find(r"\hbox{$")? + r"\hbox{$".len();
            let term = &body[a..a + body[a..pic].find("$}")?];
            let drawn = pic + body[pic..].find(r"\endpgfpicture")?;
            let h = drawn + body[drawn..].rfind(r"\hbox{")? + r"\hbox".len();
            let label = &body[h + 1..group_end(body, h)?];
            Some(format!(r"\underbrace{{{term}}}_{{{label}}}"))
        })();
        out += &rest[..i];
        out += brace.as_deref().unwrap_or(&rest[i..=end]);
        rest = &rest[end + 1..];
    }
    out + rest
}

/// The index of the `}` closing the group that opens at `s[open]` (a `{`).
fn group_end(s: &str, open: usize) -> Option<usize> {
    let mut depth = 0;
    let mut escaped = false;
    for (i, ch) in s[open..].char_indices() {
        match ch {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + i);
                }
            }
            _ => {}
        }
    }
    None
}

/// TOML frontmatter, so content.md is self-describing when read on its own.
fn frontmatter(meta: &Meta, converter: &str, source: &str) -> String {
    let mut t = toml::Table::new();
    t.insert("key".into(), meta.key.clone().into());
    t.insert("title".into(), meta.title.clone().into());
    let authors: Vec<toml::Value> = meta.author.iter().map(|a| a.display().into()).collect();
    if !authors.is_empty() {
        t.insert("authors".into(), authors.into());
    }
    if let Some(y) = meta.year() {
        t.insert("year".into(), y.into());
    }
    for (k, v) in [("doi", &meta.doi), ("url", &meta.url)] {
        if let Some(v) = v {
            t.insert(k.into(), v.clone().into());
        }
    }
    t.insert("source".into(), source.into());
    t.insert("converter".into(), converter.into());
    t.insert("converted".into(), now().into());
    format!("+++\n{t}+++\n\n")
}

/// Copy or download every image the markdown references into `images_dir` and point the
/// links at `images/<name>`. Returns the rewritten markdown and the number of images stored.
pub fn localize_images(
    md: &str,
    out_dir: &Path,
    images_dir: &Path,
    base_url: Option<&str>,
    http: &Http,
) -> (String, usize) {
    let mut names: HashMap<String, Option<String>> = HashMap::new();
    let mut used = HashSet::new();
    let mut store = |target: &str| -> Option<String> {
        names
            .entry(target.into())
            .or_insert_with(|| store_image(target, out_dir, images_dir, base_url, http, &mut used))
            .clone()
    };
    let md = re!(r#"!\[([^\]]*)\]\(\s*<?([^)\s>]+)>?(\s+"[^"]*")?\s*\)"#).replace_all(
        md,
        |c: &Captures| match store(&c[2]) {
            Some(name) => format!(
                "![{}](images/{name}{})",
                &c[1],
                c.get(3).map_or("", |m| m.as_str())
            ),
            None => c[0].to_string(),
        },
    );
    let md =
        re!(r#"(<img\b[^>]*?\bsrc\s*=\s*["'])([^"']+)(["'])"#).replace_all(&md, |c: &Captures| {
            match store(&c[2]) {
                Some(name) => format!("{}images/{name}{}", &c[1], &c[3]),
                None => c[0].to_string(),
            }
        });
    // Inline images the patterns above missed (e.g. alt text containing brackets).
    let md = re!(r"data:image/[A-Za-z0-9.+-]+(?:;[A-Za-z0-9=.+-]+)*,[A-Za-z0-9+/=%._~-]+")
        .replace_all(&md, |c: &Captures| {
            store(&c[0]).map_or(c[0].to_string(), |n| format!("images/{n}"))
        })
        .into_owned();
    let stored = names.values().flatten().count();
    (md, stored)
}

fn store_image(
    target: &str,
    out_dir: &Path,
    images_dir: &Path,
    base_url: Option<&str>,
    http: &Http,
    used: &mut HashSet<String>,
) -> Option<String> {
    let mut unique = |name: String| {
        let (stem, ext) = match name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
            _ => (name.clone(), String::new()),
        };
        let name = (1..)
            .map(|n| {
                if n == 1 {
                    name.clone()
                } else {
                    format!("{stem}-{n}{ext}")
                }
            })
            .find(|n| !used.contains(n))
            .unwrap();
        used.insert(name.clone());
        name
    };
    let (name, bytes) = if target.starts_with("data:") {
        // Snapshots inline images as data: URIs; store them as files to keep content.md small.
        let (mime, bytes) = decode_data_uri(target)?;
        let ext = match mime.as_str() {
            "image/jpeg" => "jpg",
            "image/svg+xml" => "svg",
            m => m.strip_prefix("image/")?,
        };
        (
            format!("inline-{}.{}", &sha256(&bytes)[..12], safe_file_name(ext)),
            bytes,
        )
    } else if let Some(local) = local_file(out_dir, target) {
        (url_file_name(target), std::fs::read(local).ok()?)
    } else {
        let url = match target.strip_prefix("//") {
            Some(rest) => format!("https://{rest}"),
            None if crate::util::is_http(target) => target.into(),
            None => reqwest::Url::parse(base_url?)
                .ok()?
                .join(target)
                .ok()?
                .into(),
        };
        let r = http.get_found(&url, "image/*", base_url).ok()?;
        if !r.content_type.starts_with("image/") && !looks_like_image(&r.body) {
            return None;
        }
        let mut name = url_file_name(&url);
        if !name.contains('.') {
            let ext = r
                .content_type
                .strip_prefix("image/")
                .and_then(|e| e.split(['+', ';']).next());
            name = format!("{name}.{}", safe_file_name(ext.unwrap_or("img")));
        }
        (name, r.body)
    };
    let name = unique(name);
    std::fs::write(images_dir.join(&name), bytes).ok()?;
    Some(name)
}

/// A converter-written file referenced by a relative link (never outside `out_dir`).
fn local_file(out_dir: &Path, target: &str) -> Option<std::path::PathBuf> {
    if target.contains("://") || target.starts_with("//") {
        return None;
    }
    let decoded = String::from_utf8_lossy(&crate::util::percent_decode(target)).into_owned();
    let inside = |t: &&str| !t.split(['/', '\\']).any(|p| p == "..");
    let found = [target, decoded.as_str()]
        .into_iter()
        .filter(inside)
        .map(|t| out_dir.join(t.trim_start_matches("./")))
        .find(|p| p.starts_with(out_dir) && p.is_file());
    found
}

fn url_file_name(s: &str) -> String {
    let path = s.split(['?', '#']).next().unwrap_or(s);
    safe_file_name(path.rsplit('/').next().unwrap_or("image"))
}

/// Decode `data:<mime>[;base64],<data>` into (mime, bytes).
fn decode_data_uri(s: &str) -> Option<(String, Vec<u8>)> {
    use base64::engine::general_purpose::STANDARD_NO_PAD;
    use base64::Engine;
    let (head, data) = s.strip_prefix("data:")?.split_once(',')?;
    let mime = head.split(';').next()?.trim().to_lowercase();
    let bytes = if head.split(';').any(|p| p.trim() == "base64") {
        let clean: String = data
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '=')
            .collect();
        STANDARD_NO_PAD.decode(clean).ok()?
    } else {
        crate::util::percent_decode(data)
    };
    (!bytes.is_empty()).then_some((mime, bytes))
}

fn looks_like_image(b: &[u8]) -> bool {
    [
        &b"\x89PNG"[..],
        b"\xff\xd8",
        b"GIF8",
        b"RIFF",
        b"<svg",
        b"<?xml",
    ]
    .iter()
    .any(|m| b.starts_with(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offline() -> Http {
        let mut cfg = crate::config::Config::default();
        cfg.network.enabled = false;
        Http::new(&cfg).unwrap()
    }

    #[test]
    fn localizes_images() {
        let dir = tempfile::tempdir().unwrap();
        let (out, imgs) = (dir.path().join("out"), dir.path().join("images"));
        std::fs::create_dir_all(out.join("images")).unwrap();
        std::fs::create_dir_all(&imgs).unwrap();
        std::fs::write(out.join("images/a.jpg"), b"\xff\xd8xx").unwrap();
        std::fs::write(dir.path().join("secret.png"), b"x").unwrap();
        let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let md = format!("x ![](images/a.jpg) y ![f](missing.png) ![](../secret.png) ![](%2e%2e/secret.png) ![](images/a.jpg) ![d]({png})");
        let (md, n) = localize_images(&md, &out, &imgs, None, &offline());
        assert_eq!(n, 2, "{md}");
        assert!(md.starts_with("x ![](images/a.jpg) y ![f](missing.png) ![](../secret.png) ![](%2e%2e/secret.png) ![](images/a.jpg) ![d](images/inline-"), "{md}");
        assert!(imgs.join("a.jpg").is_file());
    }

    #[test]
    fn cleans_arxiv_html() {
        let html = r##"<h2 class="ltx_title"><a href="#s1">1</a> Intro <math alttext="x^2"><mi>x</mi></math></h2>
<h6 class="ltx_title ltx_title_abstract">Abstract</h6><object type="image/svg+xml" data="x/fig.svg"></object>"##;
        let out = clean_arxiv_html(html);
        assert!(
            out.contains(r#"<h2 class="ltx_title">1 Intro $x^2$</h2>"#),
            "{out}"
        );
        assert!(
            out.contains("<h2 class=\"ltx_title ltx_title_abstract\">Abstract</h2>"),
            "{out}"
        );
        assert!(out.contains(r#"<img src="x/fig.svg" alt="">"#), "{out}");
    }

    #[test]
    fn arxiv_span_tables_become_tables() {
        let html = r#"<p><span class="ltx_text">x</span><span id="t" class="ltx_tabular ltx_align_middle"><span class="ltx_tbody"><span class="ltx_tr"><span class="ltx_td ltx_th ltx_th_column"><span class="ltx_p">Coding</span></span><span class="ltx_td" colspan="2">a</span></span></span></span></p>"#;
        assert_eq!(
            clean_arxiv_html(html),
            r#"<p><span class="ltx_text">x</span><table id="t" class="ltx_tabular ltx_align_middle"><tbody class="ltx_tbody"><tr class="ltx_tr"><th class="ltx_td ltx_th ltx_th_column"><span class="ltx_p">Coding</span></th><td class="ltx_td" colspan="2">a</td></tr></tbody></table></p>"#
        );
    }

    #[test]
    fn unescapes_heading_math() {
        // As Defuddle writes `<h5>Bound for $\mathcal{V}_{a*b}^{[1]} \{x\}$ …</h5>`.
        let md = "##### Bound for $\\\\mathcal{V}\\_{a\\*b}^{\\[1\\]} \\\\{x\\\\} \\\\\\_$ and $|z|$ \\*x\\*\n\nbody $\\\\a$\n";
        assert_eq!(
            unescape_heading_math(md),
            "##### Bound for $\\mathcal{V}_{a*b}^{[1]} \\{x\\} \\_$ and $|z|$ \\*x\\*\n\nbody $\\\\a$\n"
        );
    }

    /// A TikZ brace under a term (as LaTeXML writes it) becomes `\underbrace`, and the copies
    /// of the term nested inside the equation go away.
    #[test]
    fn arxiv_drawn_braces_become_underbraces() {
        let stack = |term: &str, label: &str| {
            format!(
                r"\mathop{{\vtop{{\hbox to44.2pt{{\hss\hbox{{${term}$}}\hss}}\kern 1.2pt\hbox to44.2pt{{\hbox to44.22pt{{\vbox to2.99pt{{\pgfpicture\makeatletter\hbox{{\lxSVG@begingroup@{{_scopebegin=1}} {{}}{{{{}}}}\lxSVG@drawpath@unclipped{{M 0 0}}{{fill:none}}\hss}}\lxSVG@closescope\endpgfpicture}}}}}}\kern 2.4pt\hbox to44.2pt{{\hss\hbox{{{label}}}\hss}}}}}}"
            )
        };
        let tex = format!(
            r"{}\;=\;{}",
            stack("P(X)", r"\text{preference}"),
            stack(
                r"{\color[rgb]{0,0,1}\mathcal{A}}(X)",
                r"\text{\emph{rubrics}}"
            )
        );
        let html = format!(
            r#"<p>a</p><math alttext="{tex}" display="block"><semantics><mrow><mtext><math alttext="P(X)"><semantics><mi>P</mi><annotation encoding="application/x-tex">P(X)</annotation></semantics></math><svg></svg></mtext></mrow><annotation encoding="application/x-tex">{tex}</annotation></semantics></math><p>b <math alttext="x"><mi>x</mi></math></p>"#
        );
        let want = r"\underbrace{P(X)}_{\text{preference}}\;=\;\underbrace{{\color[rgb]{0,0,1}\mathcal{A}}(X)}_{\text{\emph{rubrics}}}";
        assert_eq!(underbraces(&tex), want);
        let out = clean_arxiv_html(&html);
        assert_eq!(
            out,
            format!(
                r#"<p>a</p><math alttext="{want}" display="block"><semantics><mrow></mrow><annotation encoding="application/x-tex">{want}</annotation></semantics></math><p>b <math alttext="x"><mi>x</mi></math></p>"#
            )
        );
        // A drawing in some other form is left alone.
        let other = r#"<math alttext="a"><annotation encoding="application/x-tex">\hbox{\pgfpicture\endpgfpicture}</annotation></math>"#;
        assert_eq!(clean_arxiv_html(other), other);
    }
}
