//! End-to-end CLI test, fully offline: a fake converter stands in for MinerU.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Run stacks; returns (exit code, stdout, stderr).
fn run(lib: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_stacks"))
        .arg("--library")
        .arg(lib)
        .args(args)
        .output()
        .expect("run stacks");
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (
        out.status.code().unwrap_or(-1),
        text(&out.stdout),
        text(&out.stderr),
    )
}

/// Run a JSON command; failures parse the error object from stderr.
fn stacks(lib: &Path, args: &[&str]) -> (i32, Value) {
    let (code, stdout, stderr) = run(lib, args);
    let json = if code == 0 || stdout.trim_start().starts_with(['{', '[']) {
        &stdout
    } else {
        &stderr
    };
    let v = serde_json::from_str(json).unwrap_or_else(|e| {
        panic!("bad json from {args:?}: {e}\nstdout: {stdout}\nstderr: {stderr}")
    });
    (code, v)
}

fn ok(lib: &Path, args: &[&str]) -> Value {
    let (code, v) = stacks(lib, args);
    assert_eq!(code, 0, "{args:?} failed: {v}");
    v
}

/// Run a text command (read, note, path, export).
fn text(lib: &Path, args: &[&str]) -> String {
    let (code, stdout, stderr) = run(lib, args);
    assert_eq!(code, 0, "{args:?} failed: {stderr}");
    stdout
}

const FAKE_CONVERTER: &str = r#"#!/bin/sh
set -e
out="$2"
mkdir -p "$out/images"
printf 'PNG' > "$out/images/fig1.png"
cat > "$out/content.md" <<'EOF'
# A Study of Widgets

## Abstract

We study widgets.

## 1 Introduction

Widgets are everywhere. Zorblax is a rare word.

![Figure 1](images/fig1.png)

## 2 Method

### 2.1 Data

We collected gizmo data.

## 3 Results

Widgets win.
EOF
"#;

// A minimal (not fully valid) PDF: enough for the magic-byte check. pdftotext finds no text
// in it, so with or without poppler installed it is identified like a PDF with no DOI.
const PDF: &[u8] = b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";

/// A new library in a temporary folder, offline, with `config` added to its stacks.toml and
/// the fake converters `converters/fake.sh` (PDF) and `converters/fake-html.sh` (HTML).
fn library(config: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let lib = dir.path().join("lib");
    ok(&lib, &["init", lib.to_str().unwrap()]);
    let toml = format!("[network]\nenabled = false\n\n{config}");
    std::fs::write(lib.join("stacks.toml"), toml).unwrap();
    for (name, script) in [
        ("fake.sh", FAKE_CONVERTER),
        ("fake-html.sh", FAKE_HTML_CONVERTER),
    ] {
        let path = lib.join("converters").join(name);
        std::fs::write(&path, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    (dir, lib)
}

#[test]
fn add_convert_read_search() {
    let (dir, lib) = library("[converters]\npdf = [\"converters/fake.sh\"]\n");
    let pdf = dir.path().join("smith_2020_widgets.pdf");
    std::fs::write(&pdf, PDF).unwrap();

    let v = ok(
        &lib,
        &[
            "add",
            pdf.to_str().unwrap(),
            "--key",
            "smith2020widgets",
            "-t",
            "status/to-read",
            "--wait",
            "--timeout",
            "60",
        ],
    );
    assert_eq!(v["status"], "added");
    assert_eq!(v["needs_review"], true);
    assert_eq!(v["conversion"]["status"], "done", "{v}");

    // Same file again → exists.
    let v = ok(&lib, &["add", pdf.to_str().unwrap()]);
    assert_eq!(v["status"], "exists");

    let item = lib.join("items/smith2020widgets");
    assert!(item.join("meta.toml").is_file());
    assert!(item.join("original.pdf").is_file());
    assert!(item.join("images/fig1.png").is_file());
    let content = std::fs::read_to_string(item.join("content.md")).unwrap();
    assert!(content.starts_with("+++\n"), "{content}");

    let show = ok(&lib, &["show", "smith"]);
    let outline = show["outline"].as_array().unwrap();
    assert!(outline.iter().any(|s| s["number"] == "2.1"));

    let r = text(&lib, &["read", "smith2020widgets", "--section", "2"]);
    assert!(
        r.contains("2.1 Data") && r.contains("gizmo") && !r.contains("Results"),
        "{r}"
    );
    let r = text(&lib, &["read", "smith2020widgets", "--section", "results"]);
    assert!(r.contains("Widgets win"), "{r}");
    // A heading that only contains the text, as the last resort.
    let r = text(&lib, &["read", "smith2020widgets", "-s", "intro"]);
    assert!(r.starts_with("## 1 Introduction"), "{r}");
    let r = text(&lib, &["read", "smith2020widgets", "--lines", "3..4"]);
    assert_eq!(r.lines().count(), 2, "{r}");
    assert_eq!(
        stacks(&lib, &["read", "smith2020widgets", "--lines", "5..2"]).0,
        2
    );
    let r = text(&lib, &["read", "smith2020widgets", "--range", "3..4"]);
    assert!(
        r.starts_with("## 1 Introduction") && r.trim_end().ends_with("## 2 Method"),
        "{r}"
    );
    let r = text(&lib, &["read", "smith2020widgets"]);
    assert!(r.starts_with("# A Study of Widgets"), "{r}");

    let s = ok(&lib, &["search", "zorblax"]);
    assert_eq!(s["count"], 1);
    let s = ok(&lib, &["search", "-t", "status"]);
    assert_eq!(s["count"], 1);
    let s = ok(&lib, &["search", "-t", "status/read"]);
    assert_eq!(s["count"], 0, "tag prefix must match whole segments");
    assert_eq!(ok(&lib, &["search", "-t", "status/"])["count"], 1);
    assert_eq!(
        ok(&lib, &["tags", "--prefix", "status/"])[0]["tag"],
        "status/to-read"
    );

    ok(&lib, &["tag", "add", "smith2020widgets", "status/read"]);
    ok(&lib, &["tag", "rm", "smith2020widgets", "status/to-read"]);
    text(
        &lib,
        &[
            "note",
            "smith2020widgets",
            "--append",
            "Gizmo methodology is weak.",
        ],
    );
    let notes = text(
        &lib,
        &["note", "smith2020widgets", "--append", "Second thought."],
    );
    assert_eq!(notes, "Gizmo methodology is weak.\n\nSecond thought.\n");
    let s = ok(&lib, &["search", "methodology"]);
    assert_eq!(s["count"], 1);

    ok(
        &lib,
        &["set", "smith2020widgets", "title", "A Study of Widgets"],
    );
    ok(
        &lib,
        &[
            "set",
            "smith2020widgets",
            "author",
            "Smith, Jane; Doe, John",
        ],
    );
    ok(&lib, &["set", "smith2020widgets", "issued", "2020-05"]);
    ok(&lib, &["set", "smith2020widgets", "needs_review", "false"]);
    let show = ok(&lib, &["show", "smith2020widgets"]);
    assert_eq!(show["year"], 2020);
    assert_eq!(show["authors"][0], "Jane Smith");

    // Hand edits are picked up by the mtime scan.
    let meta_path = item.join("meta.toml");
    let meta = std::fs::read_to_string(&meta_path).unwrap();
    std::fs::write(
        &meta_path,
        meta.replace("A Study of Widgets", "A Hand-Edited Title"),
    )
    .unwrap();
    let s = ok(&lib, &["search", "hand-edited"]);
    assert_eq!(s["count"], 1, "{s}");

    // Reindex from scratch keeps everything.
    std::fs::remove_file(lib.join(".stacks/index.sqlite")).unwrap();
    ok(&lib, &["reindex"]);
    let s = ok(&lib, &["search", "zorblax"]);
    assert_eq!(s["count"], 1);

    // Errors are structured, usage errors included.
    let (code, v) = stacks(&lib, &["show", "nope"]);
    assert_eq!(code, 3);
    assert_eq!(v["error"]["code"], "not_found");
    let (code, v) = stacks(&lib, &["list", "--kind", "blog"]);
    assert_eq!(
        (code, v["error"]["code"].as_str()),
        (2, Some("invalid_input")),
        "{v}"
    );
    let (code, out, _) = run(&lib, &["--help"]);
    assert!(code == 0 && out.contains("Usage"), "{out}");

    ok(&lib, &["rm", "smith2020widgets"]);
    let s = ok(&lib, &["list"]);
    assert_eq!(s["count"], 0);
}

#[test]
fn failed_conversion_is_reported() {
    let (dir, lib) = library("[converters]\npdf = [\"false\"]\n");
    let pdf = dir.path().join("x.pdf");
    std::fs::write(&pdf, PDF).unwrap();
    let (code, v) = stacks(
        &lib,
        &[
            "add",
            pdf.to_str().unwrap(),
            "--key",
            "x2020",
            "--wait",
            "--timeout",
            "60",
        ],
    );
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["conversion"]["status"], "failed", "{v}");
    assert!(
        v["conversion"]["error"].as_str().unwrap().contains("pdf:"),
        "{v}"
    );
    let queue = ok(&lib, &["list", "--status", "pending", "--status", "failed"]);
    assert_eq!(queue["items"][0]["key"], "x2020", "{queue}");
    let show = ok(&lib, &["show", "x2020"]);
    assert_eq!(show["conversion"]["status"], "failed");
    let (code, v) = stacks(&lib, &["read", "x2020"]);
    assert_eq!(code, 5);
    assert_eq!(v["error"]["code"], "not_ready");
    // --wait behaves the same on reconvert: a failure exits with 1.
    let (code, v) = stacks(&lib, &["reconvert", "x2020", "--wait", "--timeout", "60"]);
    assert_eq!(code, 1, "{v}");
    assert_eq!(v[0]["conversion"]["status"], "failed", "{v}");

    // A folder with a broken meta.toml is reported on every command, not silently skipped.
    std::fs::create_dir(lib.join("items/broken")).unwrap();
    std::fs::write(lib.join("items/broken/meta.toml"), "title = ").unwrap();
    let (code, _, stderr) = run(&lib, &["list"]);
    assert_eq!(code, 0);
    assert!(
        stderr.contains("\"warning\"") && stderr.contains("broken"),
        "{stderr}"
    );

    // So is a setting stacks does not know.
    std::fs::write(
        lib.join("stacks.toml"),
        "[tools]\npdftotext = \"/nonexistent\"\n",
    )
    .unwrap();
    let (code, v) = stacks(&lib, &["list"]);
    assert_eq!(
        (code, v["error"]["code"].as_str()),
        (1, Some("config")),
        "{v}"
    );
}

/// A converter that runs too long is stopped, along with everything it started: a script that
/// runs the real converter as a child must not leave that child running.
#[cfg(unix)]
#[test]
fn timed_out_conversion_stops_the_converter() {
    let (dir, lib) = library("[converters]\npdf = [\"converters/hang.sh\"]\ntimeout_secs = 3\n");
    let hang = lib.join("converters/hang.sh");
    std::fs::write(
        &hang,
        "#!/bin/sh\nsleep 300 &\necho $! > \"$STACKS_LIBRARY/child.pid\"\nwait\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hang, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let pdf = dir.path().join("x.pdf");
    std::fs::write(&pdf, PDF).unwrap();
    let (code, v) = stacks(
        &lib,
        &[
            "add",
            pdf.to_str().unwrap(),
            "--key",
            "x2020",
            "--wait",
            "--timeout",
            "60",
        ],
    );
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["conversion"]["status"], "failed", "{v}");
    assert!(
        v["conversion"]["error"]
            .as_str()
            .unwrap()
            .contains("timed out"),
        "{v}"
    );
    let pid = std::fs::read_to_string(lib.join("child.pid")).unwrap();
    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    let start = std::time::Instant::now();
    while alive() && start.elapsed() < std::time::Duration::from_secs(5) {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(
        !alive(),
        "the converter's child process {} is still running",
        pid.trim()
    );
}

// Fake HTML converter: emits markdown with an inlined (data: URI) image, as Defuddle does
// for monolith/SingleFile snapshots.
const FAKE_HTML_CONVERTER: &str = r#"#!/bin/sh
set -e
out="$2"
mkdir -p "$out"
cat > "$out/content.md" <<'MD'
Some opening words about frobnication.

![chart](data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==)

## Details

More text.
MD
"#;

const SAVED_PAGE: &str = r#"<!DOCTYPE html>
<!--
 Page saved with SingleFile
 url: https://blog.example.com/posts/frobnication/
 saved date: Sun Nov 15 2026
-->
<html lang="en"><head><title>Frobnication | Example Blog</title>
<meta property="og:site_name" content="Example Blog">
<script type="application/ld+json">{"@type":"BlogPosting","headline":"On Frobnication",
 "datePublished":"2025-02-03","author":{"@type":"Person","name":"Ada Lovelace"}}</script>
</head><body><article><p>Some opening words about frobnication.</p></article></body></html>"#;

#[test]
fn web_item_rename_export() {
    let (dir, lib) =
        library("[converters]\nhtml = [\"converters/fake-html.sh\"]\n\n[tools]\nmonolith = \"\"\n");
    assert!(
        !lib.join("AGENTS.md").exists(),
        "the guide is not copied into libraries"
    );
    let page = dir.path().join("saved.html");
    std::fs::write(&page, SAVED_PAGE).unwrap();

    let v = ok(
        &lib,
        &["add", page.to_str().unwrap(), "--wait", "--timeout", "60"],
    );
    assert_eq!(v["status"], "added", "{v}");
    let key = v["key"].as_str().unwrap().to_string();
    assert_eq!(key, "lovelace2025frobnication");
    assert_eq!(v["conversion"]["status"], "done", "{v}");

    let show = ok(&lib, &["show", &key]);
    assert_eq!(show["kind"], "web");
    assert_eq!(show["csl"]["type"], "post-weblog");
    assert_eq!(
        show["csl"]["URL"],
        "https://blog.example.com/posts/frobnication/"
    );
    let item = lib.join("items").join(&key);
    assert!(item.join("original.html").is_file());
    let content = std::fs::read_to_string(item.join("content.md")).unwrap();
    assert!(!content.contains("data:image"), "{content}");
    assert!(content.contains("# On Frobnication"), "{content}");
    let imgs: Vec<_> = std::fs::read_dir(item.join("images")).unwrap().collect();
    assert_eq!(imgs.len(), 1);

    // Same URL (with tracking junk) is recognised as a duplicate without fetching.
    let v = ok(
        &lib,
        &[
            "add",
            "https://blog.example.com/posts/frobnication?utm_source=feed",
        ],
    );
    assert_eq!(v["status"], "exists", "{v}");
    let s = ok(&lib, &["list", "--kind", "web"]);
    assert_eq!(s["count"], 1);

    // Rename updates folder, frontmatter and index.
    ok(&lib, &["rename", &key, "lovelace2025frob"]);
    let item = lib.join("items/lovelace2025frob");
    let content = std::fs::read_to_string(item.join("content.md")).unwrap();
    assert!(content.contains("key = \"lovelace2025frob\""), "{content}");
    let s = ok(&lib, &["search", "frobnication"]);
    assert_eq!(s["items"][0]["key"], "lovelace2025frob");
    let (code, _) = stacks(&lib, &["show", &key]);
    assert_eq!(code, 3);

    // Exports.
    let bib = lib.join("refs.bib");
    ok(&lib, &["export", "-o", bib.to_str().unwrap()]);
    let bib = std::fs::read_to_string(bib).unwrap();
    assert!(bib.starts_with("@misc{lovelace2025frob,"), "{bib}");
    assert!(
        bib.contains("Lovelace, Ada") && bib.contains("urldate"),
        "{bib}"
    );
    let csl: Value =
        serde_json::from_str(&text(&lib, &["export", "--format", "csl-json"])).unwrap();
    assert_eq!(csl[0]["id"], "lovelace2025frob");
    assert_eq!(csl[0]["author"][0]["family"], "Lovelace");
}

/// One HTTP/1.1 request to the web UI; returns (status, headers + body).
fn http(addr: &str, method: &str, path: &str, json: Option<&str>) -> (u16, String) {
    http_as(addr, &format!("Host: {addr}\r\n"), method, path, json)
}

/// Like `http`, with the given `Host` (and any other) header lines.
fn http_as(
    addr: &str,
    headers: &str,
    method: &str,
    path: &str,
    json: Option<&str>,
) -> (u16, String) {
    use std::io::{Read, Write};
    let mut conn = std::net::TcpStream::connect(addr).expect("connect");
    let body = json.unwrap_or("");
    let ctype = if json.is_some() {
        "Content-Type: application/json\r\n"
    } else {
        ""
    };
    write!(
        conn,
        "{method} {path} HTTP/1.1\r\n{headers}Connection: close\r\n{ctype}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut out = String::new();
    conn.read_to_string(&mut out).unwrap();
    let status = out
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, out)
}

/// Start `stacks serve` on a free port; returns the process and its address.
fn serve(lib: &Path) -> (std::process::Child, String) {
    use std::io::BufRead;
    let mut server = Command::new(env!("CARGO_BIN_EXE_stacks"))
        .arg("--library")
        .arg(lib)
        .args(["serve", "--bind", "127.0.0.1:0"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("serve");
    let mut line = String::new();
    std::io::BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let hello: Value = serde_json::from_str(&line).expect("serve prints its address");
    let addr = hello["serving"]
        .as_str()
        .unwrap()
        .trim_start_matches("http://")
        .to_string();
    (server, addr)
}

/// The JSON body of a response from `http`.
fn body_json(text: &str) -> Value {
    serde_json::from_str(text.split("\r\n\r\n").nth(1).unwrap()).unwrap()
}

/// The server has no login, so it must refuse what a page on another site could send.
#[test]
fn web_refuses_other_sites() {
    let (_dir, lib) = library("");
    let (mut server, addr) = serve(&lib);
    let port = addr.rsplit(':').next().unwrap();
    let tags = Some(r#"{"add": ["x"]}"#);

    // A site whose name was re-pointed at this computer still sends its own name.
    let evil = format!("Host: evil.example:{port}\r\n");
    let (status, text) = http_as(&addr, &evil, "GET", "/api/home", None);
    assert_eq!(status, 403, "{text}");
    assert_eq!(body_json(&text)["error"]["code"], "forbidden");

    // No reply may be embedded by another site, and the page runs only its own scripts.
    for path in ["/", "/api/home", "/api/items/none"] {
        let (_, text) = http_as(&addr, "Host: localhost\r\n", "GET", path, None);
        let head = text.split("\r\n\r\n").next().unwrap().to_lowercase();
        for want in [
            "x-frame-options: sameorigin",
            "cross-origin-resource-policy: same-origin",
            "x-content-type-options: nosniff",
        ] {
            assert!(head.contains(want), "{path}: {head}");
        }
        let policy = head.contains("content-security-policy: default-src 'self'");
        assert!(policy, "{path}: {head}");
    }
    assert_eq!(http_as(&addr, &evil, "GET", "/", None).0, 403);
    assert_eq!(http_as(&addr, "", "GET", "/api/home", None).0, 403);

    // Addresses and localhost are answered; other names once listed in stacks.toml.
    let local = format!("Host: localhost:{port}\r\n");
    assert_eq!(http_as(&addr, &local, "GET", "/api/home", None).0, 200);
    assert_eq!(http(&addr, "GET", "/api/home", None).0, 200);

    // Changes: fine from the page itself and from the browser button, refused from elsewhere.
    let from = |origin: &str| format!("Host: {addr}\r\nOrigin: {origin}\r\n");
    let post = |headers: &str| http_as(&addr, headers, "POST", "/api/items/nope/tags", tags).0;
    assert_eq!(post(&from(&format!("http://{addr}"))), 404);
    assert_eq!(post(&from("chrome-extension://abcdefghijklmnop")), 404);
    assert_eq!(post(&from("https://evil.example")), 403);
    assert_eq!(post(&from("null")), 403);
    server.kill().unwrap();

    std::fs::write(
        lib.join("stacks.toml"),
        "[web]\nhosts = [\"Mac.Example.net\"]\n",
    )
    .unwrap();
    let (mut server, addr) = serve(&lib);
    let named = "Host: mac.example.net:7878\r\n";
    assert_eq!(http_as(&addr, named, "GET", "/api/home", None).0, 200);
    server.kill().unwrap();
}

#[test]
fn web_ui_api() {
    let (dir, lib) = library("[converters]\npdf = [\"converters/fake.sh\"]\n");
    let pdf = dir.path().join("smith_2020_widgets.pdf");
    std::fs::write(&pdf, PDF).unwrap();
    let key = "smith2020widgets";
    ok(
        &lib,
        &[
            "add",
            pdf.to_str().unwrap(),
            "--key",
            key,
            "-t",
            "status/to-read",
            "-t",
            "collection/gadgets/small",
            "--wait",
            "--timeout",
            "60",
        ],
    );

    // Cover: candidates come from `show`; only files inside the item can be chosen.
    let show = ok(&lib, &["show", key]);
    assert_eq!(show["figures"][0]["path"], "images/fig1.png", "{show}");
    assert_eq!(show["cover"], Value::Null);
    assert_eq!(ok(&lib, &["list", "--no-cover"])["count"], 1);
    assert_eq!(
        stacks(&lib, &["set", key, "cover", "../../stacks.toml"]).0,
        3
    );
    ok(&lib, &["set", key, "cover", "images/fig1.png"]);
    assert_eq!(ok(&lib, &["list", "--no-cover"])["count"], 0);

    let (mut server, addr) = serve(&lib);
    let get = |path: &str| http(&addr, "GET", path, None);
    let json = body_json;

    let (code, page) = get("/");
    assert!(code == 200 && page.contains("<title>Stacks</title>"));

    let home = json(&get("/api/home").1);
    assert_eq!(home["to_read"][0]["key"], key, "{home}");
    assert_eq!(
        home["to_read"][0]["cover"],
        format!("/files/{key}/images/fig1.png")
    );
    assert_eq!(home["collections"][0]["tag"], "collection/gadgets");
    assert_eq!(home["collections"][1]["depth"], 1);
    assert_eq!(home["collections"][0]["count"], 1);

    // Full-text search as you type: prefix on the last word, passage with its section.
    let found = json(&get("/api/search?q=rare+zorb").1);
    assert_eq!(found["count"], 1, "{found}");
    let passage = &found["items"][0]["passages"][0];
    assert_eq!(passage["where"], "1 Introduction", "{found}");
    assert!(
        // The page marks the matched words; the server sends the passage as HTML.
        passage["html"].as_str().unwrap().contains("Zorblax"),
        "{found}"
    );
    assert_eq!(
        json(&get("/api/search?q=%23collection/gadgets").1)["count"],
        1
    );
    assert_eq!(json(&get("/api/search?q=%23status/read").1)["count"], 0);

    let content = json(&get(&format!("/api/items/{key}/content")).1);
    let html = content["html"].as_str().unwrap();
    assert!(
        html.contains("id=\"s3\"")
            && html.contains(&format!("src=\"/files/{key}/images/fig1.png\"")),
        "{html}"
    );

    // Writes: JSON posts only.
    let status = format!("/api/items/{key}/status");
    let detail = json(&http(&addr, "POST", &status, Some(r#"{"status":"reading"}"#)).1);
    assert_eq!(detail["status"], "reading");
    assert_eq!(http(&addr, "POST", &status, None).0, 400);
    http(
        &addr,
        "POST",
        &format!("/api/items/{key}/tags"),
        Some(r##"{"add":["#topic/widgets"],"remove":["collection/gadgets/small"]}"##),
    );
    let detail = json(
        &http(
            &addr,
            "POST",
            &format!("/api/items/{key}/notes"),
            Some(r#"{"text":"**Good** paper."}"#),
        )
        .1,
    );
    assert!(detail["notes_html"]
        .as_str()
        .unwrap()
        .contains("<strong>Good</strong>"));
    assert_eq!(
        detail["tags"],
        serde_json::json!(["status/reading", "topic/widgets"])
    );
    assert_eq!(text(&lib, &["note", key]), "**Good** paper.\n");

    // Files stay inside the item folder.
    assert_eq!(get(&format!("/files/{key}/images/fig1.png")).0, 200);
    assert_eq!(
        get(&format!("/files/{key}/%2e%2e/%2e%2e/stacks.toml")).0,
        404
    );
    assert_eq!(get("/files/..%2f..%2fstacks.toml/x").0, 404);

    server.kill().unwrap();
    server.wait().unwrap();
}

/// What the browser button does: save a page, save a paper without its PDF, send the PDF
/// afterwards, save a PDF tab, and undo a save.
#[test]
fn browser_capture() {
    use base64::Engine as _;
    let (_dir, lib) = library(
        "[converters]\npdf = [\"converters/fake.sh\"]\nhtml = [\"converters/fake.sh\"]\n\n[tools]\nmonolith = \"\"\n",
    );
    let (mut server, addr) = serve(&lib);
    let post = |path: &str, body: Value| {
        let (code, text) = http(&addr, "POST", path, Some(&body.to_string()));
        (code, body_json(&text))
    };
    let get = |path: &str| body_json(&http(&addr, "GET", path, None).1);
    let b64 = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    use serde_json::json;

    // A web page is stored as the browser sent it; saving it again adds nothing.
    let page = json!({
        "url": "https://blog.example.com/2024/05/widgets",
        "html": "<html><head><title>Widget notes</title></head><body><p>Only the browser saw this.</p></body></html>",
        "tags": ["status/to-read"],
    });
    let (code, saved) = post("/api/capture", page.clone());
    assert_eq!(code, 200, "{saved}");
    assert_eq!(saved["result"]["status"], "added", "{saved}");
    assert_eq!(saved["item"]["kind"], "web");
    assert_eq!(saved["item"]["status"], "to-read");
    assert_eq!(saved["result"]["waiting"], false);
    let web_key = saved["result"]["key"].as_str().unwrap().to_string();
    let original = std::fs::read_to_string(lib.join("items").join(&web_key).join("original.html"));
    assert!(original.unwrap().contains("Only the browser saw this."));
    assert_eq!(post("/api/capture", page).1["result"]["status"], "exists");

    // A paper's page without its PDF: the item waits.
    let paper = json!({
        "url": "https://journal.example.org/article/42",
        "html": "<html><head><meta name=\"citation_title\" content=\"A Study of Widgets\">\
                 <meta name=\"citation_author\" content=\"Smith, Ann\">\
                 <meta name=\"citation_publication_date\" content=\"2020/03/01\"></head><body></body></html>",
    });
    let (code, saved) = post("/api/capture", paper);
    assert_eq!(code, 200, "{saved}");
    assert_eq!(saved["item"]["kind"], "paper", "{saved}");
    assert_eq!(saved["result"]["waiting"], true, "{saved}");
    let key = saved["result"]["key"].as_str().unwrap().to_string();
    assert_eq!(key, "smith2020study");
    let waiting = get("/api/waiting");
    assert_eq!(waiting["count"], 1, "{waiting}");
    assert_eq!(waiting["items"][0]["key"], key.as_str());
    assert_eq!(
        waiting["items"][0]["url"],
        "https://journal.example.org/article/42"
    );
    assert_eq!(ok(&lib, &["list", "--waiting"])["count"], 1);

    // The PDF arrives: only a real PDF is accepted, and the item stops waiting.
    let pdf_route = format!("/api/items/{key}/pdf");
    assert_eq!(
        post(&pdf_route, json!({ "pdf": b64(b"<html>log in</html>") })).0,
        400
    );
    // With poppler installed, the PDF of a different paper is refused.
    if Command::new("pdftotext").arg("-v").output().is_ok() {
        let wrong = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/pdfs/buckwalter_2015_inability-obligation.pdf"
        ))
        .unwrap();
        assert_eq!(post(&pdf_route, json!({ "pdf": b64(&wrong) })).0, 409);
    }
    let (code, detail) = post(
        &pdf_route,
        json!({ "pdf": b64(PDF), "source": "https://journal.example.org/article/42.pdf" }),
    );
    assert_eq!(code, 200, "{detail}");
    assert_eq!(detail["waiting"], false);
    assert_eq!(detail["files"][0]["path"], "original.pdf", "{detail}");
    assert_eq!(get("/api/waiting")["count"], 0);

    // A PDF tab with nothing to identify it: added, flagged for review.
    let other: Vec<u8> = [PDF, b"% another file\n"].concat();
    let (code, saved) = post(
        "/api/capture",
        json!({ "url": "https://files.example.org/papers/jones_2021_gizmos.pdf", "pdf": b64(&other) }),
    );
    assert_eq!(code, 200, "{saved}");
    assert_eq!(saved["result"]["status"], "added", "{saved}");
    assert_eq!(saved["result"]["needs_review"], true);
    assert_eq!(saved["item"]["title"], "jones 2021 gizmos");
    let pdf_key = saved["result"]["key"].as_str().unwrap().to_string();

    // A paper whose page is its full text: the page is kept as a source and tried before the
    // PDF. The fake converter's few words are not a full text, so the PDF is used.
    let body = "<p>Paragraph of the paper.</p>".repeat(1000);
    let html = format!(
        "<html><head><meta name=\"citation_title\" content=\"Gadgets in Full\">\
         <meta name=\"citation_author\" content=\"Lee, Kim\">\
         <meta name=\"citation_publication_date\" content=\"2022\">\
         <meta name=\"citation_fulltext_html_url\" content=\"https://gadgets.example.org/\">\
         </head><body>{body}</body></html>"
    );
    let full: Vec<u8> = [PDF, b"% full text\n"].concat();
    let (code, saved) = post(
        "/api/capture",
        json!({ "url": "https://gadgets.example.org", "html": html, "pdf": b64(&full) }),
    );
    assert_eq!(code, 200, "{saved}");
    let full_key = saved["result"]["key"].as_str().unwrap().to_string();
    let item = lib.join("items").join(&full_key);
    assert!(item.join("source/page.html").is_file(), "{saved}");
    assert!(item.join("original.pdf").is_file(), "{saved}");

    // Let the queued conversions finish before the library is deleted.
    for _ in 0..300 {
        let queue = ok(
            &lib,
            &["list", "--status", "pending", "--status", "running"],
        );
        if queue["count"] == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(text(&lib, &["read", &key]).contains("Widgets win."));
    let show = ok(&lib, &["show", &full_key]);
    assert_eq!(show["conversion"]["converter"], "pdf", "{show}");

    // Undo a save.
    let (code, removed) = post(&format!("/api/items/{pdf_key}/remove"), json!({}));
    assert_eq!(
        (code, removed["removed"].as_str()),
        (200, Some(pdf_key.as_str()))
    );
    assert_eq!(
        http(&addr, "GET", &format!("/api/items/{pdf_key}"), None).0,
        404
    );
    assert_eq!(
        http(&addr, "GET", &format!("/api/items/{web_key}"), None).0,
        200
    );

    server.kill().unwrap();
    server.wait().unwrap();
}
