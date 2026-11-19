//! `stacks serve`: the web UI. The page, script and stylesheet are embedded in the binary; the
//! rest is a small JSON API over the library. There is no login (see `[web] bind`), so the
//! server keeps other web sites out itself: see `guard`, and writes must be JSON posts, which a
//! page on another origin cannot send without a CORS preflight.

use crate::error::{Code, Result};
use crate::ident;
use crate::index::{Hit, Query};
use crate::ingest::{self, Capture};
use crate::library::{Library, CONTENT, NOTES};
use crate::meta::{Conversion, Meta, Name, Status};
use crate::ops;
use crate::outline::{self, body_start};
use crate::util::collapse_ws;
use regex::Regex;
use serde_json::{json, Value as Json};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io::Read as _;
use std::path::{Component, Path};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tiny_http::{Header, Method, Request, Response, Server};

/// (name, content type, contents). Set STACKS_WEB_DIR to serve them from a folder instead.
const ASSETS: [(&str, &str, &str); 4] = [
    (
        "index.html",
        "text/html; charset=utf-8",
        include_str!("../assets/web/index.html"),
    ),
    (
        "app.js",
        "text/javascript; charset=utf-8",
        include_str!("../assets/web/app.js"),
    ),
    (
        "style.css",
        "text/css; charset=utf-8",
        include_str!("../assets/web/style.css"),
    ),
    (
        "favicon.svg",
        "image/svg+xml",
        include_str!("../assets/web/favicon.svg"),
    ),
];

const STATUSES: [&str; 3] = ["to-read", "reading", "read"];
const THREADS: usize = 4;
/// Marks around matched terms in passages; the page turns them into `<mark>`.
const MARK: (&str, &str) = ("\u{e000}", "\u{e001}");
const MAX_RESULTS: usize = 40;
/// Largest JSON body: ordinary writes, and ones that carry a page or a PDF (base64).
const BODY_MAX: u64 = 8 << 20;
const UPLOAD_MAX: u64 = 256 << 20;

enum Reply {
    Data {
        ctype: &'static str,
        body: Vec<u8>,
    },
    File {
        file: std::fs::File,
        ctype: &'static str,
        /// Saved pages and SVGs can carry scripts: open them without access to this origin.
        sandbox: bool,
    },
}

/// Serve the library at `root` on `addr` until the process is stopped.
pub fn serve(root: &Path, addr: &str) -> Result<()> {
    let server = Server::http(addr).map_err(|e| err!(Io, "can't listen on {addr}: {e}"))?;
    println!(
        "{}",
        json!({ "serving": format!("http://{}", server.server_addr()), "library": root })
    );
    let server = Arc::new(server);
    let workers: Vec<_> = (0..THREADS)
        .map(|_| {
            let (server, root) = (server.clone(), root.to_path_buf());
            std::thread::spawn(move || work(&server, &root))
        })
        .collect();
    for w in workers {
        let _ = w.join();
    }
    Ok(())
}

/// One request loop. Each thread has its own library handle (SQLite connections aren't shared).
fn work(server: &Server, root: &Path) {
    let mut lib: Option<Library> = None;
    let mut synced: Option<Instant> = None;
    while let Ok(mut req) = server.recv() {
        let reply = (|| {
            if lib.is_none() {
                lib = Some(Library::open(root)?);
            }
            let lib = lib.as_ref().expect("opened");
            // Pick up edits made on disk (by the CLI, an agent or an editor).
            if synced.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
                lib.sync()?;
                synced = Some(Instant::now());
            }
            handle(lib, &mut req)
        })();
        respond(req, reply);
    }
}

/// What the library page may load and run: its own files, the fonts and the math typesetter
/// it names, and images. Text converted from the web is sanitized (`render`); this is the
/// second barrier, so that a script slipping through would still not run.
const PAGE_POLICY: &str = "default-src 'self'; \
    script-src 'self' https://cdn.jsdelivr.net/npm/katex@0.16.11/; \
    style-src 'self' 'unsafe-inline' https://fonts.googleapis.com https://cdn.jsdelivr.net/npm/katex@0.16.11/; \
    font-src 'self' data: https://fonts.gstatic.com https://cdn.jsdelivr.net/npm/katex@0.16.11/; \
    img-src 'self' data: http: https:; connect-src 'self'; object-src 'none'; \
    base-uri 'none'; form-action 'none'; frame-ancestors 'self'";

/// Headers on every reply: other sites may not embed anything served here (in a frame, or as
/// an image or script to probe what the library holds), and links out do not say where the
/// reader came from.
fn shielded<R: std::io::Read>(resp: Response<R>, ctype: &str, policy: Option<&str>) -> Response<R> {
    let header = |k: &str, v: &str| Header::from_bytes(k.as_bytes(), v.as_bytes()).expect("header");
    let resp = resp
        .with_header(header("Content-Type", ctype))
        .with_header(header("X-Content-Type-Options", "nosniff"))
        .with_header(header("X-Frame-Options", "SAMEORIGIN"))
        .with_header(header("Cross-Origin-Resource-Policy", "same-origin"))
        .with_header(header("Referrer-Policy", "same-origin"));
    match policy {
        Some(p) => resp.with_header(header("Content-Security-Policy", p)),
        None => resp,
    }
}

fn respond(req: Request, reply: Result<Reply>) {
    let header = |k: &str, v: &str| Header::from_bytes(k.as_bytes(), v.as_bytes()).expect("header");
    let _ = match reply {
        Ok(Reply::Data { ctype, body }) => req.respond(
            shielded(Response::from_data(body), ctype, Some(PAGE_POLICY))
                .with_header(header("Cache-Control", "no-cache")),
        ),
        Ok(Reply::File {
            file,
            ctype,
            sandbox,
        }) => req.respond(
            shielded(
                Response::from_file(file),
                ctype,
                sandbox.then_some("sandbox"),
            )
            .with_header(header("Cache-Control", "private, max-age=300")),
        ),
        Err(e) => {
            let status = match e.code {
                Code::InvalidInput => 400,
                Code::Forbidden => 403,
                Code::NotFound => 404,
                Code::Conflict | Code::NotReady => 409,
                _ => 500,
            };
            let body = json!({ "error": e }).to_string();
            req.respond(
                shielded(Response::from_data(body), "application/json", None)
                    .with_status_code(status),
            )
        }
    };
}

/// Refuse requests that a page on some other web site could be making. There is no login, so
/// these two checks are what keeps other sites out:
/// - `Host` must be an IP address, `localhost` or a name listed in `[web] hosts`. A page on
///   evil.example whose name is re-pointed at 127.0.0.1 ("DNS rebinding") would otherwise be
///   able to read and change the library; it still sends `Host: evil.example`.
/// - A request that changes something must not come from another site's page (`Origin`). The
///   browser button is allowed: it is an extension the user installed.
fn guard(req: &Request, hosts: &[String]) -> Result<()> {
    let header = |name: &'static str| {
        (req.headers().iter())
            .find(|h| h.field.equiv(name))
            .map(|h| h.value.as_str().trim().to_ascii_lowercase())
    };
    let host = header("Host").unwrap_or_default();
    if !known_host(&host, hosts) {
        return Err(err!(
            Forbidden,
            "stacks does not answer to the name '{host}'. Use its IP address or localhost, or add the name to [web] hosts in stacks.toml"
        ));
    }
    if *req.method() == Method::Get {
        return Ok(());
    }
    match header("Origin") {
        None => Ok(()),
        Some(o) if o.starts_with("chrome-extension://") => Ok(()),
        Some(o) if (o.strip_prefix("http://").or(o.strip_prefix("https://"))) == Some(&host) => {
            Ok(())
        }
        Some(o) => Err(err!(Forbidden, "requests from {o} are not accepted")),
    }
}

/// Whether a `Host` header (`name` or `name:port`) names this server: an IP address,
/// `localhost`, or one of `extra`.
fn known_host(host: &str, extra: &[String]) -> bool {
    let name = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => match host.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
            _ => host,
        },
    };
    let name = name.trim_end_matches('.');
    name.parse::<std::net::IpAddr>().is_ok()
        || name == "localhost"
        || name.ends_with(".localhost")
        || extra.iter().any(|h| h.trim().eq_ignore_ascii_case(name))
}

fn handle(lib: &Library, req: &mut Request) -> Result<Reply> {
    guard(req, &lib.config.web.hosts)?;
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let segs: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| decode(s, false))
        .collect();
    let segs: Vec<&str> = segs.iter().map(String::as_str).collect();
    let data = |v: Json| {
        Ok(Reply::Data {
            ctype: "application/json",
            body: v.to_string().into_bytes(),
        })
    };
    match (req.method().clone(), segs.as_slice()) {
        (Method::Get, []) => asset("index.html"),
        (Method::Get, ["favicon.ico"]) => asset("favicon.svg"),
        (Method::Get, [name]) => asset(name),
        (Method::Get, ["api", "home"]) => data(home(lib)?),
        (Method::Get, ["api", "search"]) => data(search(lib, &param(query, "q"))?),
        (Method::Get, ["api", "lookup"]) => data(lookup(
            lib,
            &param(query, "text"),
            &param(query, "title"),
            param(query, "year").parse().ok(),
        )?),
        (Method::Get, ["api", "waiting"]) => data(waiting(lib)?),
        (Method::Post, ["api", "capture"]) => data(capture(lib, &read_json(req, UPLOAD_MAX)?)?),
        (Method::Get, ["api", "items", key]) => data(detail(lib, item_key(lib, key)?)?),
        (Method::Get, ["api", "items", key, "content"]) => data(content(lib, item_key(lib, key)?)?),
        (Method::Post, ["api", "items", key, action]) => {
            let key = item_key(lib, key)?;
            let limit = if *action == "pdf" {
                UPLOAD_MAX
            } else {
                BODY_MAX
            };
            let body = read_json(req, limit)?;
            match *action {
                "status" => set_status(lib, key, body["status"].as_str())?,
                "tags" => {
                    ops::tag(lib, key, &strings(&body, "add"), &strings(&body, "remove"))?;
                }
                // A PDF for this item, e.g. one the browser button downloaded. Unless forced,
                // it is refused (409) when its first pages do not show the item's title.
                "pdf" => {
                    let source = body["source"].as_str().map(str::to_string);
                    let check = body["force"].as_bool() != Some(true);
                    let res = ingest::attach_pdf(lib, key, pdf_bytes(&body)?, source, check)?;
                    start_worker(lib, &res.conversion)?;
                }
                "remove" => {
                    ops::trash(lib, key)?;
                    return data(json!({ "removed": key }));
                }
                "notes" => {
                    let text = body["text"]
                        .as_str()
                        .ok_or_else(|| err!(InvalidInput, "notes: expected {{\"text\": ...}}"))?;
                    let text = text.trim_end();
                    let nl = if text.is_empty() { "" } else { "\n" };
                    ops::notes_set(lib, key, &format!("{text}{nl}"))?;
                }
                _ => return Err(err!(NotFound, "no such action '{action}'")),
            }
            data(detail(lib, key)?)
        }
        (Method::Get, ["files", key, rest @ ..]) if !rest.is_empty() => {
            file(lib, item_key(lib, key)?, rest)
        }
        _ => Err(err!(NotFound, "no such page: {path}")),
    }
}

fn asset(name: &str) -> Result<Reply> {
    let (_, ctype, text) = ASSETS
        .iter()
        .find(|a| a.0 == name)
        .ok_or_else(|| err!(NotFound, "no such page: /{name}"))?;
    let body = std::env::var_os("STACKS_WEB_DIR")
        .and_then(|dir| std::fs::read(Path::new(&dir).join(name)).ok())
        .unwrap_or_else(|| text.as_bytes().to_vec());
    Ok(Reply::Data { ctype, body })
}

/// A request body as JSON. Requiring the JSON content type keeps other sites' pages from
/// posting here: browsers only send it cross-origin after a preflight, which gets a 404.
fn read_json(req: &mut Request, limit: u64) -> Result<Json> {
    let is_json = req
        .headers()
        .iter()
        .any(|h| h.field.equiv("Content-Type") && h.value.as_str().starts_with("application/json"));
    if !is_json {
        return Err(err!(
            InvalidInput,
            "expected Content-Type: application/json"
        ));
    }
    let mut body = Vec::new();
    req.as_reader().take(limit + 1).read_to_end(&mut body)?;
    if body.len() as u64 > limit {
        return Err(err!(InvalidInput, "request body over {} MB", limit >> 20));
    }
    serde_json::from_slice(&body).map_err(|e| err!(InvalidInput, "bad JSON body: {e}"))
}

/// A list of strings in a JSON body (tags, with or without a leading `#`).
fn strings(body: &Json, name: &str) -> Vec<String> {
    let list = body[name].as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter()
        .filter_map(Json::as_str)
        .map(|t| t.trim().trim_start_matches('#').to_string())
        .filter(|t| !t.is_empty())
        .collect()
}

/// The base64 `pdf` field of a JSON body.
fn pdf_bytes(body: &Json) -> Result<Vec<u8>> {
    use base64::Engine as _;
    let text = body["pdf"]
        .as_str()
        .ok_or_else(|| err!(InvalidInput, "expected {{\"pdf\": <base64>}}"))?;
    base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .map_err(|e| err!(InvalidInput, "pdf is not valid base64: {e}"))
}

/// Start the conversion worker if something was just queued.
fn start_worker(lib: &Library, conversion: &Conversion) -> Result<()> {
    if conversion.status == Status::Pending {
        crate::worker::spawn(lib, &std::env::current_exe()?)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Adding items (the browser button)

/// Save what a browser tab shows: `{url, html?, pdf?, tags?}`. `html` is the page as rendered,
/// `pdf` (base64) the PDF in the tab. Replies with the `add` result and the item's details.
fn capture(lib: &Library, body: &Json) -> Result<Json> {
    let url = body["url"]
        .as_str()
        .ok_or_else(|| err!(InvalidInput, "capture: expected {{\"url\": ...}}"))?;
    let c = Capture {
        url: url.into(),
        html: body["html"].as_str().map(str::to_string),
        pdf: body["pdf"]
            .is_string()
            .then(|| pdf_bytes(body))
            .transpose()?,
        tags: strings(body, "tags"),
    };
    let res = ingest::capture(lib, c)?;
    start_worker(lib, &res.conversion)?;
    Ok(json!({ "item": detail(lib, &res.key)?, "result": res }))
}

/// Papers still waiting for their PDF, newest first, each with the address to get it from.
fn waiting(lib: &Library) -> Result<Json> {
    let hits = lib.index.search(&Query {
        waiting: true,
        ..Query::default()
    })?;
    let items: Vec<Json> = (hits.iter())
        .map(|h| {
            let m = lib.load(&h.key).ok();
            let doi = m.as_ref().and_then(|m| m.doi.as_ref());
            let url = (doi.map(|d| format!("https://doi.org/{d}")))
                .or_else(|| m.as_ref().and_then(|m| m.url.clone()));
            json!({ "key": h.key, "title": h.title, "authors": h.authors, "year": h.year, "url": url })
        })
        .collect();
    Ok(json!({ "count": items.len(), "items": items }))
}

/// An existing item's key from a URL segment.
fn item_key<'a>(lib: &Library, key: &'a str) -> Result<&'a str> {
    let plain = !key.contains(['/', '\\']) && !key.starts_with('.');
    match plain && lib.exists(key) {
        true => Ok(key),
        false => Err(err!(NotFound, "no item '{key}'")),
    }
}

// ---------------------------------------------------------------------------------------------
// Home and search

fn reading_status(tags: &[String]) -> Option<&str> {
    let s = tags.iter().find_map(|t| t.strip_prefix("status/"))?;
    STATUSES.contains(&s).then_some(s)
}

fn card(h: &Hit) -> Json {
    json!({
        "key": h.key, "title": h.title, "authors": h.authors, "year": h.year, "kind": h.kind,
        "venue": h.venue, "lede": h.lede,
        "cover": h.cover.as_deref().map(|p| file_url(&h.key, p)),
        "status": reading_status(&h.tags),
        "converting": matches!(h.status.as_str(), "pending" | "running"),
    })
}

fn tagged(lib: &Library, tag: &str) -> Result<Vec<Hit>> {
    lib.index.search(&Query {
        tags: vec![tag.into()],
        ..Query::default()
    })
}

fn home(lib: &Library) -> Result<Json> {
    let prefix = lib.config.web.collections.trim_matches('/');
    let base = prefix.split('/').count();
    // Every collection tag and its ancestors below the prefix.
    let mut names = BTreeSet::new();
    for (tag, _) in lib.index.tag_counts(Some(prefix))? {
        let parts: Vec<&str> = tag.split('/').collect();
        names.extend((base + 1..=parts.len()).map(|n| parts[..n].join("/")));
    }
    let collections = names
        .iter()
        .map(|tag| {
            let hits = tagged(lib, tag)?;
            let covers: Vec<String> = hits
                .iter()
                .filter_map(|h| Some(file_url(&h.key, h.cover.as_deref()?)))
                .take(3)
                .collect();
            Ok(json!({
                "tag": tag,
                "name": tag.rsplit('/').next().unwrap_or(tag).replace(['-', '_'], " "),
                "depth": tag.split('/').count() - base - 1,
                "count": hits.len(),
                "covers": covers,
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    let cards =
        |tag: &str| Ok::<_, crate::Error>(tagged(lib, tag)?.iter().map(card).collect::<Vec<_>>());
    let tags: Vec<Json> = lib
        .index
        .tag_counts(None)?
        .into_iter()
        .map(|(tag, count)| json!({ "tag": tag, "count": count }))
        .collect();
    Ok(json!({
        "reading": cards("status/reading")?,
        "to_read": cards("status/to-read")?,
        "collections": collections,
        "collections_prefix": prefix,
        "tags": tags,
        "total": lib.index.keys()?.len(),
    }))
}

/// Free text plus inline `#tags`. A `#tag` filters when it names a tag or a tag prefix; one
/// still being typed is ignored. The last word matches as a prefix while it is being typed.
/// `*` alone lists everything.
fn search(lib: &Library, q: &str) -> Result<Json> {
    let known: Vec<String> = (lib.index.tag_counts(None)?.into_iter().map(|t| t.0)).collect();
    let (mut tags, mut words) = (Vec::new(), Vec::new());
    for tok in q.split_whitespace() {
        match tok.strip_prefix('#') {
            Some(t) => {
                let t = t.trim_end_matches('/');
                let hit = |k: &String| k == t || k.starts_with(&format!("{t}/"));
                if !t.is_empty() && known.iter().any(hit) {
                    tags.push(t.to_string());
                }
            }
            None => words.push(tok.trim_matches(['"', '*']).to_lowercase()),
        }
    }
    words.retain(|w| !w.is_empty());
    let all = q.split_whitespace().any(|t| t == "*");
    if words.is_empty() && tags.is_empty() && !all {
        return Ok(json!({ "query": q, "tags": tags, "count": 0, "items": [] }));
    }
    let typing = !q.ends_with(char::is_whitespace) && !q.trim_end().ends_with(['"', '*']);
    let last_is_word = q
        .split_whitespace()
        .last()
        .is_some_and(|t| !t.starts_with('#'));
    let mut text = words.join(" ");
    if typing && last_is_word && !text.is_empty() {
        text.push('*');
    }
    let hits = lib.index.search(&Query {
        text: (!text.is_empty()).then_some(text),
        tags: tags.clone(),
        marks: Some((MARK.0.into(), MARK.1.into())),
        limit: if words.is_empty() { 500 } else { MAX_RESULTS },
        ..Query::default()
    })?;
    let terms = (!words.is_empty()).then(|| {
        let alts: Vec<String> = words.iter().map(|w| regex::escape(w)).collect();
        Regex::new(&format!(r"(?i)\b(?:{})", alts.join("|"))).expect("escaped terms")
    });
    let items: Vec<Json> = hits
        .iter()
        .map(|h| {
            let mut c = card(h);
            if let Some(re) = &terms {
                c["title_marked"] = mark(&h.title, re).into();
                c["passages"] = passages(lib, h, re, &words).into();
            }
            c
        })
        .collect();
    Ok(json!({ "query": q, "tags": tags, "count": items.len(), "items": items }))
}

fn mark(text: &str, terms: &Regex) -> String {
    terms
        .replace_all(text, format!("{}$0{}", MARK.0, MARK.1).as_str())
        .into_owned()
}

/// Up to three excerpts around the matched terms: from the abstract, the notes and the full
/// text (with the section each one is in). Falls back to the index's own snippet, which also
/// catches stemmed matches ("obligated" for "obligation").
fn passages(lib: &Library, hit: &Hit, terms: &Regex, words: &[String]) -> Vec<Json> {
    const MAX: usize = 3;
    let mut out = Vec::new();
    let around = |label: &str, section: Option<usize>, text: &str, at: usize, len: usize| {
        json!({
            "where": label, "section": section,
            "text": mark(&excerpt(text, at, len), terms),
        })
    };
    let abstract_ = (lib.load(&hit.key).ok())
        .and_then(|m| m.abstract_)
        .map(|a| strip_tags(&a));
    for (label, text) in [
        ("Abstract", abstract_),
        ("Your notes", lib.read(&hit.key, NOTES)),
    ] {
        if let Some((text, m)) = text.as_deref().and_then(|t| Some((t, terms.find(t)?))) {
            out.push(around(label, None, text, m.start(), m.len()));
        }
    }
    if let Some(text) = lib.read(&hit.key, CONTENT) {
        let start = body_start(&text);
        let sections = outline::outline(&text);
        // (offset, length, which word) of each match.
        let found: Vec<(usize, usize, usize)> = terms
            .find_iter(&text[start..])
            .take(5000)
            .map(|m| {
                let low = m.as_str().to_lowercase();
                let word = words.iter().position(|w| low.starts_with(w)).unwrap_or(0);
                (start + m.start(), m.len(), word)
            })
            .collect();
        // Prefer places where the most distinct words occur close together.
        let mut ranked: Vec<(usize, usize)> = (0..found.len())
            .map(|i| {
                let near = found[i..].iter().take_while(|f| f.0 < found[i].0 + 200);
                (near.map(|f| f.2).collect::<BTreeSet<_>>().len(), i)
            })
            .collect();
        ranked.sort_by_key(|&(score, i)| (std::cmp::Reverse(score), i));
        let room = MAX.saturating_sub(out.len()).max(1);
        let mut picked: Vec<usize> = Vec::new();
        for (_, i) in ranked {
            let (at, _, _) = found[i];
            if picked.len() >= room {
                break;
            }
            if picked.iter().all(|&p| found[p].0.abs_diff(at) > 600) {
                picked.push(i);
            }
        }
        picked.sort();
        for i in picked {
            let (at, len, _) = found[i];
            let sec = sections.iter().rev().find(|s| s.span.start <= at);
            let label = sec.map_or("Text", |s| s.heading.as_str()).to_string();
            out.push(around(&label, sec.map(|s| s.ord), &text, at, len));
        }
    }
    if out.is_empty() {
        if let Some(s) = &hit.snippet {
            out.push(json!({ "where": "Match", "text": collapse_ws(s) }));
        }
    }
    out
}

/// About 250 bytes of `text` around `at..at+len`, cut at word boundaries, markdown removed.
fn excerpt(text: &str, at: usize, len: usize) -> String {
    let (mut a, mut b) = (at.saturating_sub(90), (at + len + 160).min(text.len()));
    while !text.is_char_boundary(a) {
        a -= 1;
    }
    while !text.is_char_boundary(b) {
        b += 1;
    }
    if a > 0 {
        a += text[a..at].find(char::is_whitespace).unwrap_or(0);
    }
    if b < text.len() {
        b = at
            + len
            + text[at + len..b]
                .rfind(char::is_whitespace)
                .unwrap_or(b - at - len);
    }
    let s = re!(r"!\[[^\]]*\]\([^)]*\)").replace_all(&text[a..b], " ");
    let s = re!(r"\[([^\]]*)\]\([^)]*\)").replace_all(&s, "$1");
    let s = collapse_ws(&s.replace(['#', '*', '|', '`'], " "));
    let (pre, post) = (
        if a > 0 { "… " } else { "" },
        if b < text.len() { " …" } else { "" },
    );
    format!("{pre}{s}{post}")
}

fn strip_tags(s: &str) -> String {
    collapse_ws(&re!(r"<[^>]+>").replace_all(s, " "))
}

// ---------------------------------------------------------------------------------------------
// Items

fn detail(lib: &Library, key: &str) -> Result<Json> {
    let m: Meta = lib.load(key)?;
    let text = lib.read(key, CONTENT);
    let notes = lib.read(key, NOTES).unwrap_or_default();
    let figures = text.as_deref().map(outline::figures).unwrap_or_default();
    let cover = (m.stacks.cover.clone())
        .or_else(|| figures.first().map(|f| f.path.clone()))
        .map(|path| {
            let caption = figures.iter().find(|f| f.path == path).and_then(|f| f.caption.clone());
            json!({ "src": file_url(key, &path), "caption": caption, "chosen": m.stacks.cover.is_some() })
        });
    let original = m.primary().map(|f| {
        let label = if f.path.ends_with(".pdf") {
            "PDF"
        } else {
            "saved page"
        };
        json!({ "url": file_url(key, &f.path), "label": label })
    });
    let files: Vec<Json> = (m.stacks.files.iter())
        .map(|f| json!({ "path": f.path, "role": f.role, "label": f.label, "url": file_url(key, &f.path) }))
        .collect();
    Ok(json!({
        "key": key,
        "title": m.title,
        "authors": m.author.iter().map(Name::display).collect::<Vec<_>>(),
        "authors_short": m.authors_short(),
        "year": m.year(),
        "date": m.issued.as_ref().map(|d| d.iso()),
        "kind": m.stacks.kind,
        "type": m.csl_type,
        "venue": m.container_title,
        "volume": m.csl_str("volume"),
        "issue": m.csl_str("issue"),
        "pages": m.csl_str("page"),
        "publisher": m.csl_str("publisher"),
        "doi": m.doi,
        "arxiv": m.stacks.arxiv,
        "url": m.url,
        "abstract": m.abstract_.as_deref().map(strip_tags),
        "tags": m.stacks.tags,
        "status": reading_status(&m.stacks.tags),
        "notes": notes,
        "notes_html": render(&notes, key, false),
        "cover": cover,
        "original": original,
        "files": files,
        "conversion": { "status": m.stacks.conversion.status, "error": m.stacks.conversion.error },
        "has_content": text.is_some(),
        "added": m.stacks.added,
        "needs_review": m.stacks.needs_review,
        "waiting": m.stacks.files.is_empty(),
    }))
}

/// A reference from a paper's reference list: its DOI and arXiv id, if the text gives them,
/// and the library item it names, if any (matched as `add` matches duplicates).
fn lookup(lib: &Library, text: &str, title: &str, year: Option<i64>) -> Result<Json> {
    let (doi, arxiv) = ident::sniff(text);
    let arxiv = arxiv
        .or_else(|| doi.as_deref().and_then(ident::arxiv_from_doi))
        .or_else(|| {
            let url = re!(r"(?i)arxiv\.org/(?:abs|pdf|html)/(\d{4}\.\d{4,5})").captures(text)?;
            Some(url[1].to_string())
        });
    let key = lib
        .index
        .find_paper(doi.as_deref(), arxiv.as_deref(), title, year)?;
    Ok(json!({ "key": key, "doi": doi, "arxiv": arxiv }))
}

fn content(lib: &Library, key: &str) -> Result<Json> {
    let m = lib.load(key)?;
    let text = lib.read(key, CONTENT).ok_or_else(|| {
        let status = m.stacks.conversion.status.as_str();
        err!(
            NotReady,
            "{key} has no converted text yet (conversion: {status})"
        )
    })?;
    Ok(json!({
        "key": key,
        "title": m.title,
        "html": render(&text[body_start(&text)..], key, true),
        "outline": outline::outline(&text),
    }))
}

/// Set the reading status tag (`status/to-read`, `status/reading`, `status/read`) or clear it.
fn set_status(lib: &Library, key: &str, status: Option<&str>) -> Result<()> {
    if let Some(s) = status.filter(|s| !STATUSES.contains(s)) {
        return Err(err!(
            InvalidInput,
            "unknown status '{s}' (to-read, reading, read)"
        ));
    }
    let mut m = lib.load(key)?;
    m.stacks.tags.retain(|t| !t.starts_with("status/"));
    m.stacks.tags.extend(status.map(|s| format!("status/{s}")));
    lib.save(&m)
}

/// Rewrites attributes of an item's rendered markdown:
/// - relative image links point at the item's folder;
/// - ids, and the in-document links to them, get an `n-` prefix (all but the heading ids
///   `s<N>` that `render` sets), so text from the web cannot carry an id the page itself uses
///   and have the page draw into it.
fn item_attrs(
    base: String,
) -> impl for<'u> Fn(&str, &str, &'u str) -> Option<Cow<'u, str>> + Send + Sync + 'static {
    let own = |id: &str| {
        id.strip_prefix('s')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    move |element, attribute, value| {
        let relative = !value.contains(':') && !value.starts_with(['/', '#']);
        Some(match (element, attribute) {
            ("img", "src") if relative => {
                format!("{base}{}", value.trim_start_matches("./")).into()
            }
            (_, "id") if !own(value) => format!("n-{value}").into(),
            ("a", "href") => match value.strip_prefix('#') {
                Some(id) if !id.is_empty() && !id.starts_with('/') && !own(id) => {
                    format!("#n-{id}").into()
                }
                _ => value.into(),
            },
            _ => value.into(),
        })
    }
}

/// Markdown (content.md, notes.md) to sanitized HTML. Converted web pages are untrusted, so
/// scripts and event handlers are removed. With `ids`, headings get `id="s<N>"`, N being the
/// outline ordinal. Math is left as TeX in `span.math` for the page to typeset.
fn render(markdown: &str, key: &str, ids: bool) -> String {
    use pulldown_cmark::{html, Event, Options, Parser, Tag};
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_MATH;
    let mut n = 0;
    let events = Parser::new_ext(markdown, opts).map(|ev| match ev {
        Event::Start(Tag::Heading {
            level,
            classes,
            attrs,
            ..
        }) if ids => {
            n += 1;
            Event::Start(Tag::Heading {
                level,
                id: Some(format!("s{n}").into()),
                classes,
                attrs,
            })
        }
        ev => ev,
    });
    let mut out = String::new();
    html::push_html(&mut out, events);
    ammonia::Builder::default()
        .add_generic_attributes(["id", "class"])
        .attribute_filter(item_attrs(format!("/files/{}/", encode(key))))
        .clean(&out)
        .to_string()
}

fn file(lib: &Library, key: &str, rest: &[&str]) -> Result<Reply> {
    let rel: std::path::PathBuf = rest.iter().collect();
    let inside = rel.components().all(|c| matches!(c, Component::Normal(_)));
    let path = lib.dir(key).join(&rel);
    if !inside || !path.is_file() {
        return Err(err!(NotFound, "no file '{}' in {key}", rel.display()));
    }
    let ext = (path.extension().and_then(|e| e.to_str()).unwrap_or("")).to_ascii_lowercase();
    let ctype = match ext.as_str() {
        "pdf" => "application/pdf",
        "html" | "htm" => "text/html; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "md" | "txt" | "toml" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    };
    Ok(Reply::File {
        file: std::fs::File::open(&path)?,
        ctype,
        sandbox: matches!(ext.as_str(), "html" | "htm" | "svg"),
    })
}

// ---------------------------------------------------------------------------------------------
// URLs

/// `/files/<key>/<path>`, percent-encoded.
fn file_url(key: &str, path: &str) -> String {
    let segs: Vec<String> = path.split('/').map(encode).collect();
    format!("/files/{}/{}", encode(key), segs.join("/"))
}

fn encode(seg: &str) -> String {
    let mut out = String::new();
    for b in seg.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Percent-decode; in a query string `+` is a space.
fn decode(s: &str, query: bool) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b.get(i + 1..i + 3))
            .and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match (b[i], hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 2;
            }
            (b'+', _) if query => out.push(b' '),
            (c, _) => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn param(query: &str, name: &str) -> String {
    query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| decode(v, true))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        let extra = ["Mac.tail1234.ts.net".to_string()];
        for ok in [
            "127.0.0.1:7878",
            "localhost:7878",
            "localhost",
            "[::1]:7878",
            "192.168.1.20:7878",
            "app.localhost:7878",
            "mac.tail1234.ts.net:7878",
        ] {
            assert!(known_host(ok, &extra), "{ok}");
        }
        for bad in [
            "",
            "evil.example:7878",
            "127.0.0.1.evil.example",
            "localhost.evil.example:7878",
            "mac",
        ] {
            assert!(!known_host(bad, &extra), "{bad}");
        }
    }

    #[test]
    fn urls() {
        assert_eq!(decode("a%20b+c%2", false), "a b+c%2");
        assert_eq!(param("x=1&q=loss+aver%23", "q"), "loss aver#");
        assert_eq!(
            file_url("k", "images/fig 1.png"),
            "/files/k/images/fig%201.png"
        );
    }

    #[test]
    fn rendering() {
        let html = render(
            "# T\n\n<script>alert(1)</script>\n\n![f](images/a.png) $x^2$\n\n## U\n",
            "key",
            true,
        );
        assert!(html.contains(r#"<h1 id="s1">T</h1>"#), "{html}");
        assert!(html.contains(r#"<h2 id="s2">U</h2>"#), "{html}");
        assert!(html.contains(r#"src="/files/key/images/a.png""#), "{html}");
        assert!(html.contains("math-inline"), "{html}");
        assert!(!html.contains("script"), "{html}");
    }

    /// Ids from the text cannot collide with ids the page uses; links to them still work.
    #[test]
    fn content_ids() {
        let html = render(
            "# T\n\n<div id=\"detail\">x</div>\n\n[a](#detail) [b](#s1) [c](#/?q=x) note[^1]\n\n[^1]: n\n",
            "key",
            true,
        );
        assert!(html.contains(r#"<div id="n-detail">"#), "{html}");
        assert!(html.contains(r##"href="#n-detail""##), "{html}");
        assert!(
            html.contains(r##"href="#s1""##) && html.contains(r#"id="s1""#),
            "{html}"
        );
        assert!(html.contains(r##"href="#/?q=x""##), "{html}");
        assert!(
            html.contains(r##"href="#n-1""##) && html.contains(r#"id="n-1""#),
            "{html}"
        );
    }

    /// The page may load the math typesetter and fonts it asks for, and nothing else.
    #[test]
    fn page_policy() {
        let app = ASSETS.iter().find(|a| a.0 == "app.js").unwrap().2;
        let katex = re!(r"const KATEX = '(https://[^']+/)dist/")
            .captures(app)
            .unwrap();
        assert!(PAGE_POLICY.contains(&format!("script-src 'self' {};", &katex[1])));
        assert!(
            !PAGE_POLICY.contains("\n") && !PAGE_POLICY.contains("  "),
            "{PAGE_POLICY}"
        );
        let page = ASSETS.iter().find(|a| a.0 == "index.html").unwrap().2;
        assert!(!page.contains("<script>") && !page.contains(" onclick="));
    }

    #[test]
    fn excerpts() {
        let text = format!("{} needle {}", "word ".repeat(60), "tail ".repeat(60));
        let at = text.find("needle").unwrap();
        let e = excerpt(&text, at, 6);
        assert!(
            e.starts_with("… word") && e.ends_with("tail …") && e.contains(" needle "),
            "{e}"
        );
        assert!(e.len() < 300);
    }
}
