//! End-to-end CLI test, fully offline: a fake converter stands in for MinerU.

use serde_json::Value;
use std::path::Path;
use std::process::Command;

fn stacks(lib: &Path, args: &[&str]) -> (i32, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_stacks"))
        .arg("--library")
        .arg(lib)
        .arg("--json")
        .args(args)
        .output()
        .expect("run stacks");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!(
            "bad json from {args:?}: {e}\nstdout: {stdout}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (out.status.code().unwrap_or(-1), v)
}

fn ok(lib: &Path, args: &[&str]) -> Value {
    let (code, v) = stacks(lib, args);
    assert_eq!(code, 0, "{args:?} failed: {v}");
    v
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
    assert_eq!(v["result"]["status"], "added");
    assert_eq!(v["result"]["needs_review"], true);
    assert_eq!(v["conversion"]["status"], "done", "{v}");

    // Same file again → exists.
    let v = ok(&lib, &["add", pdf.to_str().unwrap()]);
    assert_eq!(v["result"]["status"], "exists");

    let item = lib.join("items/smith2020widgets");
    assert!(item.join("meta.toml").is_file());
    assert!(item.join("original.pdf").is_file());
    assert!(item.join("images/fig1.png").is_file());
    let content = std::fs::read_to_string(item.join("content.md")).unwrap();
    assert!(content.starts_with("+++\n"), "{content}");

    let show = ok(&lib, &["show", "smith"]);
    let outline = show["outline"].as_array().unwrap();
    assert!(outline.iter().any(|s| s["number"] == "2.1"));

    let r = ok(&lib, &["read", "smith2020widgets", "--section", "2"]);
    let text = r["text"].as_str().unwrap();
    assert!(
        text.contains("2.1 Data") && text.contains("gizmo") && !text.contains("Results"),
        "{text}"
    );

    let r = ok(&lib, &["read", "smith2020widgets", "--heading", "results"]);
    assert!(r["text"].as_str().unwrap().contains("Widgets win"));

    let s = ok(&lib, &["search", "zorblax"]);
    assert_eq!(s["count"], 1);
    let s = ok(&lib, &["search", "-t", "status"]);
    assert_eq!(s["count"], 1);
    let s = ok(&lib, &["search", "-t", "status/read"]);
    assert_eq!(s["count"], 0, "tag prefix must match whole segments");

    ok(&lib, &["tag", "add", "smith2020widgets", "status/read"]);
    ok(&lib, &["tag", "rm", "smith2020widgets", "status/to-read"]);
    ok(
        &lib,
        &[
            "note",
            "smith2020widgets",
            "--append",
            "Gizmo methodology is weak.",
        ],
    );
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
    assert_eq!(v["result"]["status"], "added", "{v}");
    let key = v["result"]["id"].as_str().unwrap().to_string();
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
    assert_eq!(v["result"]["status"], "exists", "{v}");
    let s = ok(&lib, &["list", "--kind", "web"]);
    assert_eq!(s["count"], 1);

    // Rename updates folder, frontmatter and index.
    ok(&lib, &["rename", &key, "lovelace2025frob"]);
    let item = lib.join("items/lovelace2025frob");
    let content = std::fs::read_to_string(item.join("content.md")).unwrap();
    assert!(content.contains("id = \"lovelace2025frob\""), "{content}");
    let s = ok(&lib, &["search", "frobnication"]);
    assert_eq!(s["items"][0]["id"], "lovelace2025frob");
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
    let csl = ok(&lib, &["export", "--format", "csl-json"]);
    assert_eq!(csl[0]["id"], "lovelace2025frob");
    assert_eq!(csl[0]["author"][0]["family"], "Lovelace");
}
