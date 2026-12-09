//! Integration tests for `/api/files/*` and directory-scoped `/preview/{ticket}/*`.

mod common;

use std::net::SocketAddr;
use std::path::Path;

use gateterm_server::config::FilesConfig;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
}

async fn send_raw_http_get(addr: SocketAddr, raw_target: &str) -> u16 {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET {raw_target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8_lossy(&buf);
    let status_line = text.lines().next().expect("missing HTTP status line");
    status_line
        .split_whitespace()
        .nth(1)
        .expect("missing HTTP status code")
        .parse::<u16>()
        .expect("invalid HTTP status code")
}

fn header_str<'a>(resp: &'a reqwest::Response, name: &str) -> Option<&'a str> {
    resp.headers().get(name).and_then(|v| v.to_str().ok())
}

fn assert_preview_error_headers(resp: &reqwest::Response, context: &str) {
    assert_eq!(
        header_str(resp, "cache-control"),
        Some("no-store"),
        "{context}: missing Cache-Control: no-store"
    );
    assert_eq!(
        header_str(resp, "referrer-policy"),
        Some("no-referrer"),
        "{context}: missing Referrer-Policy: no-referrer"
    );
    assert_eq!(
        header_str(resp, "x-content-type-options"),
        Some("nosniff"),
        "{context}: missing X-Content-Type-Options: nosniff"
    );
    assert_eq!(
        header_str(resp, "access-control-allow-origin"),
        Some("*"),
        "{context}: missing Access-Control-Allow-Origin: *"
    );
}

fn is_64_lower_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn create_escape_link(target_file: &Path, target_dir: &Path, link_file: &Path, link_dir: &Path) -> (bool, bool) {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target_file, link_file).unwrap();
        std::os::unix::fs::symlink(target_dir, link_dir).unwrap();
        (true, true)
    }
    #[cfg(windows)]
    {
        let file_ok = match std::os::windows::fs::symlink_file(target_file, link_file) {
            Ok(()) => true,
            Err(err)
                if err.kind() == std::io::ErrorKind::PermissionDenied
                    || err.raw_os_error() == Some(1314) =>
            {
                false
            }
            Err(err) => panic!("failed to create symlink_file: {err}"),
        };
        let dir_ok = match std::os::windows::fs::symlink_dir(target_dir, link_dir) {
            Ok(()) => true,
            Err(err)
                if err.kind() == std::io::ErrorKind::PermissionDenied
                    || err.raw_os_error() == Some(1314) =>
            {
                // Fall back to an unprivileged NTFS directory junction so traversal
                // escape protection is still exercised on non-elevated Windows hosts.
                let status = std::process::Command::new("cmd")
                    .args([
                        "/C",
                        "mklink",
                        "/J",
                        &link_dir.to_string_lossy(),
                        &target_dir.to_string_lossy(),
                    ])
                    .status()
                    .unwrap();
                status.success()
            }
            Err(err) => panic!("failed to create symlink_dir: {err}"),
        };
        (file_ok, dir_ok)
    }
}

#[tokio::test]
async fn requires_bearer_on_all_api_files_routes() {
    let dir = tempfile::tempdir().unwrap();
    let sample = dir.path().join("hello.md");
    std::fs::write(&sample, "# hello\n").unwrap();
    let sample_str = sample.to_str().unwrap();

    let addr = common::start_test_server_with_files("secret-token", FilesConfig::default()).await;
    let http = client();

    for (label, auth) in [
        ("missing header", None),
        ("wrong token", Some("Bearer wrong-token")),
    ] {
        let mut meta_req = http
            .get(format!("http://{addr}/api/files/meta"))
            .query(&[("path", sample_str), ("token", "secret-token")]);
        let mut content_req = http
            .get(format!("http://{addr}/api/files/content"))
            .query(&[("path", sample_str), ("token", "secret-token")]);
        let mut preview_req = http
            .post(format!("http://{addr}/api/files/preview?token=secret-token"))
            .json(&json!({ "path": sample_str }));

        if let Some(h) = auth {
            meta_req = meta_req.header("Authorization", h);
            content_req = content_req.header("Authorization", h);
            preview_req = preview_req.header("Authorization", h);
        }

        let r_meta = meta_req.send().await.unwrap();
        assert_eq!(r_meta.status(), 401, "meta ({label})");
        let meta_err: Value = r_meta.json().await.unwrap();
        assert_eq!(meta_err["error"], "unauthorized");

        let r_content = content_req.send().await.unwrap();
        assert_eq!(r_content.status(), 401, "content ({label})");
        let content_err: Value = r_content.json().await.unwrap();
        assert_eq!(content_err["error"], "unauthorized");

        let r_preview = preview_req.send().await.unwrap();
        assert_eq!(r_preview.status(), 401, "preview ({label})");
        let preview_err: Value = r_preview.json().await.unwrap();
        assert_eq!(preview_err["error"], "unauthorized");
    }

    // Also verify missing query/body without auth still returns 401 (auth runs before extractors).
    let unauth_no_query = http
        .get(format!("http://{addr}/api/files/meta"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_no_query.status(), 401);
}

#[tokio::test]
async fn respects_files_disabled_gate() {
    let dir = tempfile::tempdir().unwrap();
    let sample = dir.path().join("a.html");
    std::fs::write(&sample, "<h1>hi</h1>").unwrap();
    let sample_str = sample.to_str().unwrap();

    let cfg = FilesConfig {
        enabled: false,
        ..Default::default()
    };
    let addr = common::start_test_server_with_files("tok", cfg).await;
    let http = client();

    let r_meta = http
        .get(format!("http://{addr}/api/files/meta"))
        .bearer_auth("tok")
        .query(&[("path", sample_str)])
        .send()
        .await
        .unwrap();
    assert_eq!(r_meta.status(), 403);
    assert_eq!(header_str(&r_meta, "cache-control"), Some("no-store"));
    let body: Value = r_meta.json().await.unwrap();
    assert_eq!(body["error"], "disabled");
    assert!(body["message"].as_str().is_some_and(|m| !m.is_empty()));

    let r_content = http
        .get(format!("http://{addr}/api/files/content"))
        .bearer_auth("tok")
        .query(&[("path", sample_str)])
        .send()
        .await
        .unwrap();
    assert_eq!(r_content.status(), 403);
    let body: Value = r_content.json().await.unwrap();
    assert_eq!(body["error"], "disabled");

    let r_preview = http
        .post(format!("http://{addr}/api/files/preview"))
        .bearer_auth("tok")
        .json(&json!({ "path": sample_str }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_preview.status(), 403);
    let body: Value = r_preview.json().await.unwrap();
    assert_eq!(body["error"], "disabled");

    let fake_ticket = "a".repeat(64);
    let r_serve = http
        .get(format!("http://{addr}/preview/{fake_ticket}/a.html"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_serve.status(), 404);
    assert_preview_error_headers(&r_serve, "disabled preview 404");
}

#[tokio::test]
async fn meta_and_content_return_structured_json_and_enforce_limits_and_svg_csp() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();

    let docs_dir = root.path().join("docs");
    std::fs::create_dir_all(&docs_dir).unwrap();

    let md_path = docs_dir.join("notes.md");
    std::fs::write(&md_path, "# Title\n\nHello 世界\n").unwrap();

    let png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRfake-png-body";
    let png_path = docs_dir.join("shot.png");
    std::fs::write(&png_path, png_bytes).unwrap();

    let svg_bytes = br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#;
    let svg_path = docs_dir.join("diagram.svg");
    std::fs::write(&svg_path, svg_bytes).unwrap();

    let html_bytes = b"<!doctype html><html><body>hi</body></html>";
    let html_path = docs_dir.join("index.html");
    std::fs::write(&html_path, html_bytes).unwrap();

    let bin_path = docs_dir.join("blob.bin");
    std::fs::write(&bin_path, b"\x00\x01\x02\x03\xFF\xFE").unwrap();

    let big_txt_path = docs_dir.join("huge.txt");
    std::fs::write(&big_txt_path, vec![b'a'; 128]).unwrap();

    let big_png_path = docs_dir.join("huge.png");
    let mut huge_png = b"\x89PNG\r\n\x1a\n".to_vec();
    huge_png.extend(vec![0u8; 300]);
    std::fs::write(&big_png_path, &huge_png).unwrap();

    let lossy_log_path = docs_dir.join("mixed.log");
    std::fs::write(&lossy_log_path, b"ok \xFF\xFE end\n").unwrap();

    let outside_file = outside.path().join("secret.md");
    std::fs::write(&outside_file, "# secret").unwrap();

    let cfg = FilesConfig {
        enabled: true,
        max_text_bytes: 64,
        max_file_bytes: 256,
        preview_ttl_secs: 600,
        allowed_roots: vec![root.path().to_path_buf()],
    };
    let addr = common::start_test_server_with_files("tok", cfg).await;
    let http = client();

    // 1) Valid Markdown: meta + content + relative resolution via base_file
    let r = http
        .get(format!("http://{addr}/api/files/meta"))
        .bearer_auth("tok")
        .query(&[
            ("path", "notes.md"),
            ("cwd", root.path().to_str().unwrap()),
            ("base_file", html_path.to_str().unwrap()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(header_str(&r, "cache-control"), Some("no-store"));
    let meta: Value = r.json().await.unwrap();
    assert_eq!(meta["name"], "notes.md");
    assert_eq!(meta["kind"], "markdown");
    assert_eq!(meta["mime"], "text/markdown; charset=utf-8");
    assert_eq!(meta["size"], "# Title\n\nHello 世界\n".len() as u64);
    assert!(meta["modified_at"].as_u64().is_some());
    assert_eq!(meta["previewable"], true);
    assert!(meta["reason"].is_null());
    assert!(meta["path"].as_str().is_some_and(|p| p.ends_with("notes.md")));

    let r = http
        .get(format!("http://{addr}/api/files/content"))
        .bearer_auth("tok")
        .query(&[("path", md_path.to_str().unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(header_str(&r, "content-type"), Some("text/markdown; charset=utf-8"));
    assert_eq!(header_str(&r, "cache-control"), Some("no-store"));
    assert_eq!(header_str(&r, "x-content-type-options"), Some("nosniff"));
    assert_eq!(header_str(&r, "x-gateterm-file-kind"), Some("markdown"));
    assert!(header_str(&r, "x-gateterm-file-path").is_some_and(|p| !p.is_empty()));
    assert!(header_str(&r, "content-security-policy").is_none());
    assert_eq!(r.text().await.unwrap(), "# Title\n\nHello 世界\n");

    // 2) Valid PNG
    let r = http
        .get(format!("http://{addr}/api/files/meta"))
        .bearer_auth("tok")
        .query(&[("path", png_path.to_str().unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let meta: Value = r.json().await.unwrap();
    assert_eq!(meta["kind"], "image");
    assert_eq!(meta["mime"], "image/png");
    assert_eq!(meta["previewable"], true);
    assert!(meta["reason"].is_null());

    let r = http
        .get(format!("http://{addr}/api/files/content"))
        .bearer_auth("tok")
        .query(&[("path", png_path.to_str().unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(header_str(&r, "content-type"), Some("image/png"));
    assert_eq!(header_str(&r, "cache-control"), Some("no-store"));
    assert_eq!(header_str(&r, "x-content-type-options"), Some("nosniff"));
    assert_eq!(header_str(&r, "x-gateterm-file-kind"), Some("image"));
    assert!(header_str(&r, "content-security-policy").is_none());
    assert_eq!(r.bytes().await.unwrap().as_ref(), png_bytes);

    // 3) Valid SVG must carry strict sandbox CSP + nosniff
    let r = http
        .get(format!("http://{addr}/api/files/meta"))
        .bearer_auth("tok")
        .query(&[("path", svg_path.to_str().unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let meta: Value = r.json().await.unwrap();
    assert_eq!(meta["kind"], "image");
    assert_eq!(meta["mime"], "image/svg+xml");
    assert_eq!(meta["previewable"], true);

    let r = http
        .get(format!("http://{addr}/api/files/content"))
        .bearer_auth("tok")
        .query(&[("path", svg_path.to_str().unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(header_str(&r, "content-type"), Some("image/svg+xml"));
    assert_eq!(
        header_str(&r, "content-security-policy"),
        Some("default-src 'none'; sandbox")
    );
    assert_eq!(header_str(&r, "x-content-type-options"), Some("nosniff"));
    assert_eq!(header_str(&r, "cache-control"), Some("no-store"));
    assert_eq!(header_str(&r, "x-gateterm-file-kind"), Some("image"));
    assert_eq!(r.bytes().await.unwrap().as_ref(), svg_bytes);

    // 4) HTML source via /api/files/content is allowed (for Wayland source-view fallback)
    let r = http
        .get(format!("http://{addr}/api/files/content"))
        .bearer_auth("tok")
        .query(&[("path", html_path.to_str().unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(header_str(&r, "content-type"), Some("text/html; charset=utf-8"));
    assert_eq!(header_str(&r, "x-gateterm-file-kind"), Some("html"));
    assert_eq!(r.bytes().await.unwrap().as_ref(), html_bytes);

    // 5) Binary file: meta reports previewable=false reason="binary"; content returns 415
    let r = http
        .get(format!("http://{addr}/api/files/meta"))
        .bearer_auth("tok")
        .query(&[("path", bin_path.to_str().unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let meta: Value = r.json().await.unwrap();
    assert_eq!(meta["kind"], "binary");
    assert_eq!(meta["previewable"], false);
    assert_eq!(meta["reason"], "binary");

    let r = http
        .get(format!("http://{addr}/api/files/content"))
        .bearer_auth("tok")
        .query(&[("path", bin_path.to_str().unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 415);
    assert_eq!(header_str(&r, "cache-control"), Some("no-store"));
    let err: Value = r.json().await.unwrap();
    assert_eq!(err["error"], "binary");
    assert!(err["message"].as_str().is_some_and(|m| !m.is_empty()));

    // 6) Oversized text file (> max_text_bytes = 64): meta reason="too_large"; content returns 413
    let r = http
        .get(format!("http://{addr}/api/files/meta"))
        .bearer_auth("tok")
        .query(&[("path", big_txt_path.to_str().unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let meta: Value = r.json().await.unwrap();
    assert_eq!(meta["kind"], "text");
    assert_eq!(meta["previewable"], false);
    assert_eq!(meta["reason"], "too_large");

    let r = http
        .get(format!("http://{addr}/api/files/content"))
        .bearer_auth("tok")
        .query(&[("path", big_txt_path.to_str().unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 413);
    let err: Value = r.json().await.unwrap();
    assert_eq!(err["error"], "too_large");
    assert_eq!(err["limit"], 64);

    // 7) Oversized image (> max_file_bytes = 256): meta reason="too_large"; content returns 413
    let r = http
        .get(format!("http://{addr}/api/files/meta"))
        .bearer_auth("tok")
        .query(&[("path", big_png_path.to_str().unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let meta: Value = r.json().await.unwrap();
    assert_eq!(meta["kind"], "image");
    assert_eq!(meta["previewable"], false);
    assert_eq!(meta["reason"], "too_large");

    let r = http
        .get(format!("http://{addr}/api/files/content"))
        .bearer_auth("tok")
        .query(&[("path", big_png_path.to_str().unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 413);
    let err: Value = r.json().await.unwrap();
    assert_eq!(err["error"], "too_large");
    assert_eq!(err["limit"], 256);

    // 8) Lossy UTF-8 text file (.log with invalid UTF-8 bytes) succeeds with valid UTF-8 replacement
    let r = http
        .get(format!("http://{addr}/api/files/content"))
        .bearer_auth("tok")
        .query(&[("path", lossy_log_path.to_str().unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let body = r.text().await.unwrap();
    assert_eq!(body, "ok \u{FFFD}\u{FFFD} end\n");

    // 9) Missing file returns structured JSON 404 { "error": "not_found" }
    let missing = docs_dir.join("does-not-exist.md");
    for resp in [
        http.get(format!("http://{addr}/api/files/meta"))
            .bearer_auth("tok")
            .query(&[("path", missing.to_str().unwrap())])
            .send()
            .await
            .unwrap(),
        http.get(format!("http://{addr}/api/files/content"))
            .bearer_auth("tok")
            .query(&[("path", missing.to_str().unwrap())])
            .send()
            .await
            .unwrap(),
        http.post(format!("http://{addr}/api/files/preview"))
            .bearer_auth("tok")
            .json(&json!({ "path": missing.to_str().unwrap() }))
            .send()
            .await
            .unwrap(),
    ] {
        assert_eq!(resp.status(), 404);
        let err: Value = resp.json().await.unwrap();
        assert_eq!(err["error"], "not_found");
        assert!(err["message"].as_str().is_some_and(|m| !m.is_empty()));
    }

    // 10) Directory -> 400 is_directory; outside allowed_roots -> 403 outside_allowed_roots;
    //     relative without base -> 400 missing_base_dir; remote host -> 400 remote_host_rejected
    let r_dir = http
        .get(format!("http://{addr}/api/files/meta"))
        .bearer_auth("tok")
        .query(&[("path", docs_dir.to_str().unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(r_dir.status(), 400);
    assert_eq!(r_dir.json::<Value>().await.unwrap()["error"], "is_directory");

    let r_out = http
        .get(format!("http://{addr}/api/files/meta"))
        .bearer_auth("tok")
        .query(&[("path", outside_file.to_str().unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(r_out.status(), 403);
    assert_eq!(
        r_out.json::<Value>().await.unwrap()["error"],
        "outside_allowed_roots"
    );

    let r_missing_base = http
        .get(format!("http://{addr}/api/files/meta"))
        .bearer_auth("tok")
        .query(&[("path", "docs/notes.md")])
        .send()
        .await
        .unwrap();
    assert_eq!(r_missing_base.status(), 400);
    assert_eq!(
        r_missing_base.json::<Value>().await.unwrap()["error"],
        "missing_base_dir"
    );

    let r_remote = http
        .get(format!("http://{addr}/api/files/meta"))
        .bearer_auth("tok")
        .query(&[("path", "file://evil.com/share/secret.txt")])
        .send()
        .await
        .unwrap();
    assert_eq!(r_remote.status(), 400);
    assert_eq!(
        r_remote.json::<Value>().await.unwrap()["error"],
        "remote_host_rejected"
    );
}

#[tokio::test]
async fn preview_ticket_serves_html_and_relative_assets_with_security_headers_and_blocks_escape() {
    let parent = tempfile::tempdir().unwrap();
    let repo = parent.path().join("repo");
    let docs = repo.join("docs");
    let assets = repo.join("assets");
    let outside_dir = parent.path().join("outside");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::create_dir_all(&assets).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    let report_html = docs.join("report.html");
    let report_body = "<!doctype html><html><body><img src=\"../assets/shot.png\"></body></html>";
    std::fs::write(&report_html, report_body).unwrap();

    let shot_png = assets.join("shot.png");
    let shot_bytes = b"\x89PNG\r\n\x1a\npreview-asset-png";
    std::fs::write(&shot_png, shot_bytes).unwrap();

    let icon_svg = assets.join("icon.svg");
    let icon_bytes = br#"<svg xmlns="http://www.w3.org/2000/svg"></svg>"#;
    std::fs::write(&icon_svg, icon_bytes).unwrap();

    // Non-ASCII & space filename to verify percent-encoding round-trip in entry_url.
    let cjk_dir = docs.join("设计 #1");
    std::fs::create_dir_all(&cjk_dir).unwrap();
    let cjk_html = cjk_dir.join("报告 01.html");
    std::fs::write(&cjk_html, "<h1>中文报告</h1>").unwrap();

    // Sensitive file outside <repo> (both direct sibling and inside outside_dir)
    let sibling_outside = parent.path().join("outside.txt");
    std::fs::write(&sibling_outside, "TOP_SECRET_SIBLING").unwrap();
    let outside_secret = outside_dir.join("secret.txt");
    std::fs::write(&outside_secret, "TOP_SECRET_DIR").unwrap();

    // Symlink(s) inside <repo> pointing outside <repo>
    let link_file = repo.join("escape.txt");
    let link_dir = repo.join("escape_dir");
    let (file_link_ok, dir_link_ok) =
        create_escape_link(&outside_secret, &outside_dir, &link_file, &link_dir);

    let addr = common::start_test_server_with_files("tok", FilesConfig::default()).await;
    let http = client();

    // 1) POST /api/files/preview on <repo>/docs/report.html with cwd = <repo>
    let resp = http
        .post(format!("http://{addr}/api/files/preview"))
        .bearer_auth("tok")
        .json(&json!({
            "path": report_html.to_str().unwrap(),
            "cwd": repo.to_str().unwrap(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(header_str(&resp, "cache-control"), Some("no-store"));
    let preview: Value = resp.json().await.unwrap();
    let ticket = preview["ticket"].as_str().unwrap();
    assert!(is_64_lower_hex(ticket), "ticket must be 64 lowercase hex: {ticket}");
    assert_eq!(
        preview["entry_url"],
        format!("/preview/{ticket}/docs/report.html")
    );
    assert_eq!(preview["name"], "report.html");
    assert_eq!(preview["kind"], "html");
    assert_eq!(preview["expires_in_secs"], 600);
    assert!(preview["path"].as_str().is_some_and(|p| p.ends_with("report.html")));

    // 2) GET entry_url (NO Bearer token needed) -> 200 + all HTML security headers
    let entry_url = preview["entry_url"].as_str().unwrap();
    let r_html = http
        .get(format!("http://{addr}{entry_url}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_html.status(), 200);
    assert_eq!(header_str(&r_html, "content-type"), Some("text/html; charset=utf-8"));
    assert_eq!(header_str(&r_html, "referrer-policy"), Some("no-referrer"));
    assert_eq!(header_str(&r_html, "access-control-allow-origin"), Some("*"));
    assert_eq!(header_str(&r_html, "cache-control"), Some("no-store"));
    assert_eq!(header_str(&r_html, "x-content-type-options"), Some("nosniff"));
    assert_eq!(
        header_str(&r_html, "content-security-policy"),
        Some("frame-ancestors 'self'")
    );
    assert_eq!(r_html.text().await.unwrap(), report_body);

    // 3) GET /preview/<ticket>/assets/shot.png -> 200 + image/png + headers (NO frame-ancestors)
    let r_png = http
        .get(format!("http://{addr}/preview/{ticket}/assets/shot.png"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_png.status(), 200);
    assert_eq!(header_str(&r_png, "content-type"), Some("image/png"));
    assert_eq!(header_str(&r_png, "referrer-policy"), Some("no-referrer"));
    assert_eq!(header_str(&r_png, "access-control-allow-origin"), Some("*"));
    assert_eq!(header_str(&r_png, "cache-control"), Some("no-store"));
    assert_eq!(header_str(&r_png, "x-content-type-options"), Some("nosniff"));
    assert!(
        header_str(&r_png, "content-security-policy").is_none(),
        "non-HTML/SVG asset must not set frame-ancestors CSP"
    );
    assert_eq!(r_png.bytes().await.unwrap().as_ref(), shot_bytes);

    // 3b) GET /preview/<ticket>/assets/icon.svg -> 200 + SVG sandbox CSP
    let r_svg = http
        .get(format!("http://{addr}/preview/{ticket}/assets/icon.svg"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_svg.status(), 200);
    assert_eq!(header_str(&r_svg, "content-type"), Some("image/svg+xml"));
    assert_eq!(
        header_str(&r_svg, "content-security-policy"),
        Some("default-src 'none'; sandbox")
    );

    // 3c) Percent-encoded non-ASCII + space + `#` entry_url round-trip
    let r_cjk_ticket = http
        .post(format!("http://{addr}/api/files/preview"))
        .bearer_auth("tok")
        .json(&json!({
            "path": cjk_html.to_str().unwrap(),
            "cwd": repo.to_str().unwrap(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_cjk_ticket.status(), 200);
    let cjk_entry = r_cjk_ticket.json::<Value>().await.unwrap()["entry_url"]
        .as_str()
        .unwrap()
        .to_string();
    let r_cjk_html = http
        .get(format!("http://{addr}{cjk_entry}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_cjk_html.status(), 200);
    assert_eq!(r_cjk_html.text().await.unwrap(), "<h1>中文报告</h1>");

    // 4) Path traversal & escape attempts MUST be blocked (403 or 404, never 200)
    // 4a) Raw unnormalized `../outside.txt` over TCP
    let raw_dotdot_status = send_raw_http_get(addr, &format!("/preview/{ticket}/../outside.txt")).await;
    assert_eq!(raw_dotdot_status, 403, "raw ../ traversal must return 403");

    // 4b) Client-normalized `/preview/<ticket>/../outside.txt` (becomes `/preview/outside.txt`) must not fall through to SPA 200
    let norm_dotdot = http
        .get(format!("http://{addr}/preview/{ticket}/../outside.txt"))
        .send()
        .await
        .unwrap();
    assert!(
        norm_dotdot.status() == 403 || norm_dotdot.status() == 404,
        "normalized ../ must return 403 or 404, got {}",
        norm_dotdot.status()
    );

    // 4c) Percent-encoded `docs/%2e%2e/%2e%2e/outside.txt` (raw wire request -> 403;
    //     reqwest normalizes %2e%2e per WHATWG URL -> /preview/outside.txt -> 404, never SPA 200)
    let raw_encoded_dotdot = send_raw_http_get(
        addr,
        &format!("/preview/{ticket}/docs/%2e%2e/%2e%2e/outside.txt"),
    )
    .await;
    assert_eq!(
        raw_encoded_dotdot, 403,
        "raw encoded %2e%2e traversal must return 403"
    );
    let encoded_dotdot = http
        .get(format!("http://{addr}/preview/{ticket}/docs/%2e%2e/%2e%2e/outside.txt"))
        .send()
        .await
        .unwrap();
    assert!(
        encoded_dotdot.status() == 403 || encoded_dotdot.status() == 404,
        "reqwest encoded %2e%2e traversal must return 403 or 404, got {}",
        encoded_dotdot.status()
    );

    // 4d) Backslash traversal (%5c) — both via reqwest and raw TCP
    let raw_backslash = send_raw_http_get(
        addr,
        &format!("/preview/{ticket}/docs%5c..%5c..%5coutside.txt"),
    )
    .await;
    assert_eq!(raw_backslash, 403, "raw %5c backslash traversal must return 403");
    let backslash_traversal = http
        .get(format!("http://{addr}/preview/{ticket}/docs%5c..%5c..%5coutside.txt"))
        .send()
        .await
        .unwrap();
    assert!(
        backslash_traversal.status() == 403 || backslash_traversal.status() == 404,
        "backslash traversal must return 403 or 404, got {}",
        backslash_traversal.status()
    );

    let raw_backslash_root =
        send_raw_http_get(addr, &format!("/preview/{ticket}/..%5coutside.txt")).await;
    assert_eq!(raw_backslash_root, 403, "raw root %5c traversal must return 403");
    let backslash_root = http
        .get(format!("http://{addr}/preview/{ticket}/..%5coutside.txt"))
        .send()
        .await
        .unwrap();
    assert!(
        backslash_root.status() == 403 || backslash_root.status() == 404,
        "root backslash traversal must return 403 or 404, got {}",
        backslash_root.status()
    );

    // 4e) Windows drive prefix attempt (raw wire + reqwest)
    let raw_drive = send_raw_http_get(addr, &format!("/preview/{ticket}/C%3A/Windows/win.ini")).await;
    assert_eq!(raw_drive, 403, "raw drive colon segment must return 403");
    let drive_attempt = http
        .get(format!("http://{addr}/preview/{ticket}/C%3A/Windows/win.ini"))
        .send()
        .await
        .unwrap();
    assert_eq!(drive_attempt.status(), 403, "drive colon segment must return 403");
    assert_preview_error_headers(&drive_attempt, "drive colon 403");

    // 4e-1) Encoded slash traversal (`..%2foutside.txt`) and directory target (`docs`) -> 403
    let raw_encoded_slash =
        send_raw_http_get(addr, &format!("/preview/{ticket}/..%2foutside.txt")).await;
    assert_eq!(raw_encoded_slash, 403, "encoded slash traversal must return 403");
    let dir_target = http
        .get(format!("http://{addr}/preview/{ticket}/docs"))
        .send()
        .await
        .unwrap();
    assert_eq!(dir_target.status(), 403, "directory inside scope_root must return 403");
    assert_preview_error_headers(&dir_target, "directory target 403");

    // 4e-2) Entire `/preview` namespace is sealed: `/preview`, `/preview/`, `/preview//foo`,
    //       `/preview/<ticket>`, and `/preview/<ticket>/` MUST all return 404 with preview
    //       security + CORS headers and NEVER fall through to SPA `index.html` (200).
    for sealed_path in [
        "/preview".to_string(),
        "/preview/".to_string(),
        "/preview//foo".to_string(),
        format!("/preview/{ticket}"),
        format!("/preview/{ticket}/"),
    ] {
        let resp = http
            .get(format!("http://{addr}{sealed_path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            404,
            "sealed preview path {sealed_path} must return 404, never SPA 200"
        );
        assert_preview_error_headers(&resp, &sealed_path);
    }
    assert_eq!(
        send_raw_http_get(addr, "/preview//foo").await,
        404,
        "raw GET /preview//foo must return 404"
    );

    // 4f) Symlink / junction escape pointing outside <repo>
    if file_link_ok {
        let sym_file = http
            .get(format!("http://{addr}/preview/{ticket}/escape.txt"))
            .send()
            .await
            .unwrap();
        assert_eq!(sym_file.status(), 403, "file symlink escape must return 403");
    }
    if dir_link_ok {
        let sym_dir = http
            .get(format!("http://{addr}/preview/{ticket}/escape_dir/secret.txt"))
            .send()
            .await
            .unwrap();
        assert_eq!(sym_dir.status(), 403, "dir symlink/junction escape must return 403");
    }
    assert!(
        file_link_ok || dir_link_ok,
        "at least one symlink/junction escape test must execute on this host"
    );

    // 5) Unknown ticket returns 404
    let unknown_ticket = "0".repeat(64);
    let r_unknown = http
        .get(format!("http://{addr}/preview/{unknown_ticket}/docs/report.html"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_unknown.status(), 404);

    // 6) Expired ticket (preview_ttl_secs = 0) returns 404
    let zero_ttl_addr = common::start_test_server_with_files(
        "tok",
        FilesConfig {
            preview_ttl_secs: 0,
            ..Default::default()
        },
    )
    .await;
    let r_zero = http
        .post(format!("http://{zero_ttl_addr}/api/files/preview"))
        .bearer_auth("tok")
        .json(&json!({
            "path": report_html.to_str().unwrap(),
            "cwd": repo.to_str().unwrap(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_zero.status(), 200);
    let zero_entry = r_zero.json::<Value>().await.unwrap()["entry_url"]
        .as_str()
        .unwrap()
        .to_string();
    let r_expired = http
        .get(format!("http://{zero_ttl_addr}{zero_entry}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_expired.status(), 404, "expired ticket must return 404");

    // 7) Issuing > 256 tickets evicts the least-recently-used ticket
    let lru_addr = common::start_test_server_with_files("tok", FilesConfig::default()).await;
    let mut entry_urls = Vec::with_capacity(256);
    for _ in 0..256 {
        let r = http
            .post(format!("http://{lru_addr}/api/files/preview"))
            .bearer_auth("tok")
            .json(&json!({
                "path": report_html.to_str().unwrap(),
                "cwd": repo.to_str().unwrap(),
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        entry_urls.push(
            r.json::<Value>().await.unwrap()["entry_url"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }

    // Touch ticket #0 so ticket #1 becomes the least-recently-used ticket.
    let touch_first = http
        .get(format!("http://{lru_addr}{}", entry_urls[0]))
        .send()
        .await
        .unwrap();
    assert_eq!(touch_first.status(), 200);

    // Issue the 257th ticket: ticket #1 must be evicted, while #0 and #257 remain valid.
    let r_257 = http
        .post(format!("http://{lru_addr}/api/files/preview"))
        .bearer_auth("tok")
        .json(&json!({
            "path": report_html.to_str().unwrap(),
            "cwd": repo.to_str().unwrap(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_257.status(), 200);
    let entry_257 = r_257.json::<Value>().await.unwrap()["entry_url"]
        .as_str()
        .unwrap()
        .to_string();

    assert_eq!(
        http.get(format!("http://{lru_addr}{}", entry_urls[0]))
            .send()
            .await
            .unwrap()
            .status(),
        200,
        "recently-used ticket #0 must survive LRU eviction"
    );
    assert_eq!(
        http.get(format!("http://{lru_addr}{}", entry_urls[1]))
            .send()
            .await
            .unwrap()
            .status(),
        404,
        "least-recently-used ticket #1 must be evicted"
    );
    assert_eq!(
        http.get(format!("http://{lru_addr}{entry_257}"))
            .send()
            .await
            .unwrap()
            .status(),
        200,
        "newly issued 257th ticket must be valid"
    );

    // 8) HTML outside cwd narrows scope_root to its parent directory; allowed_roots and
    //    max_file_bytes are also enforced on /preview/{ticket}/* subresources.
    let outside_nested = outside_dir.join("nested");
    std::fs::create_dir_all(&outside_nested).unwrap();
    let outside_html = outside_nested.join("ext.html");
    std::fs::write(&outside_html, "<h1>external</h1>").unwrap();
    let r_ext = http
        .post(format!("http://{addr}/api/files/preview"))
        .bearer_auth("tok")
        .json(&json!({
            "path": outside_html.to_str().unwrap(),
            "cwd": repo.to_str().unwrap(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_ext.status(), 200);
    let ext_preview: Value = r_ext.json().await.unwrap();
    let ext_ticket = ext_preview["ticket"].as_str().unwrap();
    assert_eq!(
        ext_preview["entry_url"],
        format!("/preview/{ext_ticket}/ext.html"),
        "HTML outside cwd must scope to its parent dir"
    );
    assert_eq!(
        http.get(format!("http://{addr}/preview/{ext_ticket}/ext.html"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        send_raw_http_get(addr, &format!("/preview/{ext_ticket}/../secret.txt")).await,
        403,
        "outside-cwd ticket must not escape its parent dir"
    );

    let big_asset = assets.join("oversized.png");
    let mut big_asset_bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    big_asset_bytes.extend(vec![0u8; 400]);
    std::fs::write(&big_asset, &big_asset_bytes).unwrap();

    let strict_addr = common::start_test_server_with_files(
        "tok",
        FilesConfig {
            enabled: true,
            max_file_bytes: 256,
            max_text_bytes: 256,
            preview_ttl_secs: 600,
            allowed_roots: vec![docs.clone()],
        },
    )
    .await;
    let r_strict = http
        .post(format!("http://{strict_addr}/api/files/preview"))
        .bearer_auth("tok")
        .json(&json!({
            "path": report_html.to_str().unwrap(),
            "cwd": repo.to_str().unwrap(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_strict.status(), 200);
    let strict_ticket = r_strict.json::<Value>().await.unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_string();
    // assets/shot.png is inside cwd (scope_root) but outside allowed_roots ([docs]) -> 403
    assert_eq!(
        http.get(format!("http://{strict_addr}/preview/{strict_ticket}/assets/shot.png"))
            .send()
            .await
            .unwrap()
            .status(),
        403,
        "preview subresource outside allowed_roots must return 403"
    );

    let limit_addr = common::start_test_server_with_files(
        "tok",
        FilesConfig {
            enabled: true,
            max_file_bytes: 256,
            max_text_bytes: 256,
            preview_ttl_secs: 600,
            allowed_roots: vec![repo.clone()],
        },
    )
    .await;
    let r_lim = http
        .post(format!("http://{limit_addr}/api/files/preview"))
        .bearer_auth("tok")
        .json(&json!({
            "path": report_html.to_str().unwrap(),
            "cwd": repo.to_str().unwrap(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_lim.status(), 200);
    let lim_ticket = r_lim.json::<Value>().await.unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_string();
    let r_lim_asset = http
        .get(format!("http://{limit_addr}/preview/{lim_ticket}/assets/oversized.png"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r_lim_asset.status(),
        413,
        "preview subresource exceeding max_file_bytes must return 413"
    );
    assert_preview_error_headers(&r_lim_asset, "oversized preview asset 413");
}

#[tokio::test]
async fn single_file_guarded_ticket_blocks_existing_and_nonexistent_probes_uniformly() {
    use std::sync::Arc;
    use gateterm_server::app::{serve, AppState};
    use gateterm_server::config::WindowSize;
    use gateterm_server::files::tickets::PreviewTicketStore;
    use gateterm_server::session::manager::SessionManager;

    let root = tempfile::tempdir().unwrap();
    let allowed = root.path().join("report.html");
    let existing = root.path().join("secret.txt");
    let sub = root.path().join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let nested_same = sub.join("report.html");
    std::fs::write(&allowed, "<h1>root report</h1>").unwrap();
    std::fs::write(&existing, "root secret").unwrap();
    std::fs::write(&nested_same, "<h1>nested</h1>").unwrap();

    let canonical_root = std::fs::canonicalize(root.path()).unwrap();
    let canonical_allowed = std::fs::canonicalize(&allowed).unwrap();

    let tickets = Arc::new(PreviewTicketStore::new());
    let ticket = tickets.issue(canonical_root, Some(canonical_allowed));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = AppState {
        manager: SessionManager::new(1 << 20, WindowSize::default()),
        token: "tok".into(),
        launchers: Arc::new(Vec::new()),
        listen_port: addr.port(),
        agents: Default::default(),
        agent_sessions: Arc::new(gateterm_server::agent::store::AgentSessionStore::new()),
        cloud: Default::default(),
        web_title: Default::default(),
        mcp: Default::default(),
        files: FilesConfig::default(),
        preview_tickets: tickets,
    };
    tokio::spawn(async move { serve(listener, state).await.unwrap() });

    let http = client();
    let ok = http
        .get(format!("http://{addr}/preview/{ticket}/report.html"))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
    assert_eq!(ok.text().await.unwrap(), "<h1>root report</h1>");

    // Existing file, non-existing file, and nested same-name file must all uniformly return 403
    // with preview CORS + security headers (preventing any 403-vs-404 host existence oracle).
    for probe in ["secret.txt", "does_not_exist.txt", "sub/report.html"] {
        let resp = http
            .get(format!("http://{addr}/preview/{ticket}/{probe}"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            403,
            "single_file-guarded ticket must uniformly return 403 for {probe}"
        );
        assert_preview_error_headers(&resp, probe);
    }
}

#[tokio::test]
async fn preview_ticket_sets_frame_ancestors_csp_for_xhtml_documents() {
    let dir = tempfile::tempdir().unwrap();
    let entry_html = dir.path().join("index.html");
    let xht_doc = dir.path().join("doc.xht");
    std::fs::write(&entry_html, "<!doctype html><html><body>ok</body></html>").unwrap();
    let xht_body = r#"<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p>xhtml</p></body></html>"#;
    std::fs::write(&xht_doc, xht_body).unwrap();

    let addr = common::start_test_server_with_files("tok", FilesConfig::default()).await;
    let http = client();

    let r_ticket = http
        .post(format!("http://{addr}/api/files/preview"))
        .bearer_auth("tok")
        .json(&json!({
            "path": entry_html.to_str().unwrap(),
            "cwd": dir.path().to_str().unwrap(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_ticket.status(), 200);
    let ticket = r_ticket.json::<Value>().await.unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_string();

    let r_xht = http
        .get(format!("http://{addr}/preview/{ticket}/doc.xht"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_xht.status(), 200);
    let ct = header_str(&r_xht, "content-type").unwrap_or("");
    assert!(
        ct.starts_with("application/xhtml+xml"),
        "expected application/xhtml+xml content-type for .xht, got {ct:?}"
    );
    assert_eq!(
        header_str(&r_xht, "content-security-policy"),
        Some("frame-ancestors 'self'"),
        "XHTML documents served via /preview must carry frame-ancestors 'self' CSP"
    );
    assert_eq!(r_xht.text().await.unwrap(), xht_body);
}
