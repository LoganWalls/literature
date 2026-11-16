//! End-to-end CLI test, fully offline: a fake converter stands in for MinerU.

use serde_json::Value;
use std::path::Path;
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
    let json = if code == 0 || stdout.trim_start().starts_with('{') {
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

// A minimal (not fully valid) PDF: enough for the magic-byte check.
const PDF: &[u8] = b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";

#[test]
fn add_convert_read_search() {
    let dir = tempfile::tempdir().unwrap();
    let lib = dir.path().join("lib");
    ok(&lib, &["init", lib.to_str().unwrap()]);

    // Offline config with a fake PDF converter.
    std::fs::write(
        lib.join("stacks.toml"),
        "[converters]\npdf = [\"converters/fake.sh\"]\n\n[network]\nenabled = false\n\n[tools]\npdftotext = \"/nonexistent\"\npdfinfo = \"/nonexistent\"\n",
    )
    .unwrap();
    let fake = lib.join("converters/fake.sh");
    std::fs::write(&fake, FAKE_CONVERTER).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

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
    let r = text(&lib, &["read", "smith2020widgets", "--heading", "results"]);
    assert!(r.contains("Widgets win"), "{r}");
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

    // Errors are structured.
    let (code, v) = stacks(&lib, &["show", "nope"]);
    assert_eq!(code, 3);
    assert_eq!(v["error"]["code"], "not_found");

    ok(&lib, &["rm", "smith2020widgets"]);
    let s = ok(&lib, &["list"]);
    assert_eq!(s["count"], 0);
}

#[test]
fn failed_conversion_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let lib = dir.path().join("lib");
    ok(&lib, &["init", lib.to_str().unwrap()]);
    std::fs::write(
        lib.join("stacks.toml"),
        "[converters]\npdf = [\"false\"]\n\n[network]\nenabled = false\n\n[tools]\npdftotext = \"/nonexistent\"\n",
    )
    .unwrap();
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
    let jobs = ok(&lib, &["jobs"]);
    assert_eq!(jobs["items"][0]["key"], "x2020", "{jobs}");
    let show = ok(&lib, &["show", "x2020"]);
    assert_eq!(show["conversion"]["status"], "failed");
    let (code, v) = stacks(&lib, &["read", "x2020"]);
    assert_eq!(code, 5);
    assert_eq!(v["error"]["code"], "not_ready");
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
    let dir = tempfile::tempdir().unwrap();
    let lib = dir.path().join("lib");
    ok(&lib, &["init", lib.to_str().unwrap()]);
    assert!(lib.join("AGENTS.md").is_file());
    std::fs::write(
        lib.join("stacks.toml"),
        "[converters]\nhtml = [\"converters/fake-html.sh\"]\n\n[network]\nenabled = false\n\n[tools]\nmonolith = \"\"\n",
    )
    .unwrap();
    let fake = lib.join("converters/fake-html.sh");
    std::fs::write(&fake, FAKE_HTML_CONVERTER).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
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
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{ctype}Content-Length: {}\r\n\r\n{body}",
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

#[test]
fn web_ui_api() {
    use std::io::BufRead;
    let dir = tempfile::tempdir().unwrap();
    let lib = dir.path().join("lib");
    ok(&lib, &["init", lib.to_str().unwrap()]);
    std::fs::write(
        lib.join("stacks.toml"),
        "[converters]\npdf = [\"converters/fake.sh\"]\n\n[network]\nenabled = false\n\n[tools]\npdftotext = \"/nonexistent\"\npdfinfo = \"/nonexistent\"\n",
    )
    .unwrap();
    let fake = lib.join("converters/fake.sh");
    std::fs::write(&fake, FAKE_CONVERTER).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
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

    let mut server = Command::new(env!("CARGO_BIN_EXE_stacks"))
        .arg("--library")
        .arg(&lib)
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
    let get = |path: &str| http(&addr, "GET", path, None);
    let json = |text: &str| -> Value {
        serde_json::from_str(text.split("\r\n\r\n").nth(1).unwrap()).unwrap()
    };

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
        passage["text"]
            .as_str()
            .unwrap()
            .contains("\u{e000}Zorb\u{e001}lax"),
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
