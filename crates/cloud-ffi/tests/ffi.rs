use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post, put};
use gateterm_cloud_ffi::{
    CloudAccount, CloudFfiError, FfiClipboardEvent, FfiFileLinkTarget, FfiMdBlock, FfiMdLinkKind,
    Purpose, TermEngine, join_soft_wrapped_path_input, normalize_manual_file_input,
    parse_file_link_target, parse_markdown,
};
use serde_json::{Value, json};

type Seen = Arc<Mutex<Vec<(String, Option<String>, Value)>>>;

/// 最小假 Cloud:登录成功(密码 "wrongpw" 除外,回 400 wrong_password);
/// 推送登记在 token 为 "revoked" 时回 401 unauthorized;
/// 验证码接口在邮箱为 "ratelimited@example.com" 时回 429 + Retry-After。
async fn fake() -> (String, Seen) {
    let seen: Seen = Arc::default();
    let s1 = seen.clone();
    let s2 = seen.clone();
    let s3 = seen.clone();
    let s4 = seen.clone();
    let s5 = seen.clone();
    let app = Router::new()
        .route("/v1/push-config", get(|headers: HeaderMap| async move {
            assert_eq!(headers.get("authorization").unwrap(), "Bearer oct_dev");
            axum::Json(json!({"platform":"aliyun","app_key":"123456"}))
        }))
        .route(
            "/v1/auth/mobile/token",
            post(move |axum::Json(body): axum::Json<Value>| {
                let seen = s4.clone();
                async move {
                    seen.lock()
                        .unwrap()
                        .push(("mobile-token".into(), None, body));
                    axum::Json(json!({"token":"oct_phone","email":"phone@example.com"}))
                }
            }),
        )
        .route(
            "/v1/auth/logout",
            post(move |headers: HeaderMap| {
                let seen = s5.clone();
                async move {
                    seen.lock().unwrap().push((
                        "logout".into(),
                        headers
                            .get("authorization")
                            .map(|v| v.to_str().unwrap().to_string()),
                        Value::Null,
                    ));
                    StatusCode::NO_CONTENT
                }
            }),
        )
        .route(
            "/v1/auth/login",
            post(move |axum::Json(b): axum::Json<Value>| {
                let s = s1.clone();
                async move {
                    s.lock().unwrap().push(("login".into(), None, b.clone()));
                    if b["password"] == "wrongpw" {
                        return (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "wrong_password"}))).into_response();
                    }
                    (StatusCode::OK, axum::Json(json!({"token": "oct_dev", "account_id": "a1"}))).into_response()
                }
            }),
        )
        .route(
            "/v1/push-target",
            put(move |h: HeaderMap, axum::Json(b): axum::Json<Value>| {
                let s = s2.clone();
                async move {
                    let auth = h.get("authorization").map(|v| v.to_str().unwrap().to_string());
                    let revoked = b["push_token"] == "revoked";
                    s.lock().unwrap().push(("push".into(), auth, b));
                    if revoked {
                        (StatusCode::UNAUTHORIZED, axum::Json(json!({"error": "unauthorized"})))
                    } else {
                        (StatusCode::NO_CONTENT, axum::Json(json!(null)))
                    }
                }
            }),
        )
        .route(
            "/v1/auth/email-code",
            post(move |axum::Json(b): axum::Json<Value>| {
                let s = s3.clone();
                async move {
                    s.lock().unwrap().push(("email-code".into(), None, b.clone()));
                    if b["email"] == "ratelimited@example.com" {
                        let mut headers = HeaderMap::new();
                        headers.insert("retry-after", "42".parse().unwrap());
                        return (StatusCode::TOO_MANY_REQUESTS, headers, axum::Json(json!({"error": "rate_limited"}))).into_response();
                    }
                    (StatusCode::OK, axum::Json(json!(null))).into_response()
                }
            }),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, seen)
}

#[tokio::test]
async fn login_as_device_then_register_push_target() {
    let (url, seen) = fake().await;
    let dir = tempfile::tempdir().unwrap();
    let acct = CloudAccount::new(dir.path().join("cloud.json").display().to_string(), "Pixel 9".into());
    assert!(acct.status().is_none());

    let st = acct.login(url.clone(), " A@Example.com ".into(), "pw-pw-pw".into()).await.unwrap();
    assert_eq!(st.email, "a@example.com");
    assert_eq!(acct.status().unwrap().url, url);

    acct.register_push_target("fcm".into(), "fcm-tok".into()).await.unwrap();
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen[0].2["client"], json!({"kind": "device", "label": "Pixel 9"}));
    assert_eq!(seen[1].1.as_deref(), Some("Bearer oct_dev"));
    assert_eq!(seen[1].2, json!({"platform": "fcm", "push_token": "fcm-tok"}));
}

#[tokio::test]
async fn native_bridge_negotiates_aliyun_without_exposing_credentials() {
    let (url, seen) = fake().await;
    let dir = tempfile::tempdir().unwrap();
    let account = CloudAccount::new(dir.path().join("cloud.json").display().to_string(), "Android".into());
    account.login(url, "phone@example.com".into(), "password".into()).await.unwrap();
    let route = account.push_config().await.unwrap();
    assert_eq!(route.platform, "aliyun");
    assert_eq!(route.app_key.as_deref(), Some("123456"));
    account.register_push_target(route.platform, "aliyun-device-id".into()).await.unwrap();
    let calls = seen.lock().unwrap();
    assert_eq!(calls[1].2, json!({"platform":"aliyun","push_token":"aliyun-device-id"}));
}

#[tokio::test]
async fn browser_login_saves_device_credentials_and_registers_pushes() {
    let (url, seen) = fake().await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("cloud.json");
    let account = CloudAccount::new(path.display().to_string(), "Android phone".into());
    let callback = "ai.eclosion.gateterm.android://cloud/auth/callback";
    let status = account
        .finish_browser_login(
            url,
            "single-use-code".into(),
            "private-verifier".into(),
            callback.into(),
        )
        .await
        .unwrap();
    assert_eq!(status.email, "phone@example.com");
    let creds = gateterm_cloud_client::credentials::load(&path)
        .unwrap()
        .unwrap();
    assert!(creds.server_id.is_none());
    account
        .register_push_target("fcm".into(), "fcm-token".into())
        .await
        .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen[0].2,
        json!({"code":"single-use-code","code_verifier":"private-verifier","redirect_uri":callback})
    );
    assert_eq!(seen[1].1.as_deref(), Some("Bearer oct_phone"));
}

#[tokio::test]
async fn browser_login_revokes_the_issued_token_when_local_save_fails() {
    let (url, seen) = fake().await;
    let directory = tempfile::tempdir().unwrap();
    let blocker = directory.path().join("not-a-directory");
    std::fs::write(&blocker, b"file").unwrap();
    let account = CloudAccount::new(
        blocker.join("cloud.json").display().to_string(),
        "phone".into(),
    );
    let error = account
        .finish_browser_login(
            url,
            "code".into(),
            "verifier".into(),
            "ai.eclosion.gateterm.android://cloud/auth/callback".into(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, CloudFfiError::Local { .. }));
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|(operation, auth, _)| operation == "logout"
                && auth.as_deref() == Some("Bearer oct_phone"))
    );
}

#[tokio::test]
async fn unauthorized_maps_to_error_code_and_clears_login() {
    let (url, _seen) = fake().await;
    let dir = tempfile::tempdir().unwrap();
    let acct = CloudAccount::new(dir.path().join("cloud.json").display().to_string(), "p".into());
    acct.login(url, "a@example.com".into(), "pw-pw-pw".into()).await.unwrap();
    let err = acct.register_push_target("fcm".into(), "revoked".into()).await.unwrap_err();
    assert!(matches!(err, CloudFfiError::Unauthorized), "{err:?}");
    assert!(acct.status().is_none());
}

#[tokio::test]
async fn not_logged_in_is_its_own_error() {
    let dir = tempfile::tempdir().unwrap();
    let acct = CloudAccount::new(dir.path().join("cloud.json").display().to_string(), "p".into());
    assert!(matches!(acct.request_delete_code().await, Err(CloudFfiError::NotLoggedIn)));
}

#[tokio::test]
async fn rate_limited_maps_retry_after() {
    let (url, _seen) = fake().await;
    let dir = tempfile::tempdir().unwrap();
    let acct = CloudAccount::new(dir.path().join("cloud.json").display().to_string(), "p".into());
    let err = acct.request_code(url, "ratelimited@example.com".into(), Purpose::Register).await.unwrap_err();
    assert!(matches!(err, CloudFfiError::RateLimited { retry_after: Some(42) }), "{err:?}");
}

#[tokio::test]
async fn api_error_maps_code() {
    let (url, _seen) = fake().await;
    let dir = tempfile::tempdir().unwrap();
    let acct = CloudAccount::new(dir.path().join("cloud.json").display().to_string(), "p".into());
    let err = acct.login(url, "a@example.com".into(), "wrongpw".into()).await.unwrap_err();
    assert!(matches!(&err, CloudFfiError::Api { code } if code == "wrong_password"), "{err:?}");
}


#[test]
fn term_engine_encodes_kitty_and_win32_keys() {
    let engine = TermEngine::new(80, 24, 1000);
    assert_eq!(engine.state().kitty_keyboard_flags, 0);

    // Push Kitty keyboard mode flags = 3 (DISAMBIGUATE_ESC_CODES | REPORT_EVENT_TYPES)
    let st = engine.write(b"\x1b[>3u".to_vec());
    assert_eq!(st.kitty_keyboard_flags, 3);

    // Shift+Enter -> CSI 13;2u
    let shift_enter = engine.encode_key(
        "enter".into(),
        13,
        true,
        false,
        false,
        false,
        "linux".into(),
        false,
    );
    assert_eq!(shift_enter, b"\x1b[13;2u");

    // Ctrl+J release -> CSI 106;5:3u
    let ctrl_j_rel = engine.encode_key(
        "j".into(),
        b'j' as u32,
        false,
        false,
        true,
        true,
        "linux".into(),
        false,
    );
    assert_eq!(ctrl_j_rel, b"\x1b[106;5:3u");

    // Windows win32-input-mode takes precedence over Kitty flags
    let win32_shift_enter = engine.encode_key(
        "enter".into(),
        13,
        true,
        false,
        false,
        false,
        "windows".into(),
        true,
    );
    assert_eq!(
        win32_shift_enter,
        b"\x1b[13;28;13;1;16;1_\x1b[13;28;13;0;16;1_"
    );

    // OSC 52, OSC 5522, and DECSET 5522 clipboard events
    assert!(!engine.state().kitty_clipboard_paste_mode);
    let st_clip = engine.write(b"\x1b]52;c;aGVsbG8=\x07\x1b[?5522h".to_vec());
    assert!(st_clip.kitty_clipboard_paste_mode);
    assert_eq!(
        engine.drain_clipboard_events(),
        vec![FfiClipboardEvent::Write {
            mime: "text/plain".into(),
            data: b"hello".to_vec(),
        }]
    );

    // Validated OSC 8 hyperlinks
    engine.write(b"\x1b]8;;https://example.com\x1b\\L\x1b]8;;\x1b\\".to_vec());
    assert_eq!(
        engine.hyperlink_at(0, 0).as_deref(),
        Some("https://example.com")
    );
    assert_eq!(engine.hyperlink_at(1, 0), None);
}

#[test]
fn markdown_local_links_image_blocks_line_anchors_and_osc8_file_uri() {
    let md = "\
![shot](./a.png)

see ![inline](./b.png) and [doc](docs/spec.md#L10-L20) and [web](https://example.com)

![ext](https://example.com/c.png)
";
    let doc = parse_markdown(md.into());
    assert_eq!(doc.root.len(), 3);

    assert_eq!(
        doc.blocks[doc.root[0] as usize],
        FfiMdBlock::Image {
            alt: "shot".into(),
            src: "./a.png".into(),
        }
    );

    match &doc.blocks[doc.root[1] as usize] {
        FfiMdBlock::Paragraph { runs } => {
            assert!(runs.iter().any(|r| r.text == "[inline]"
                && r.link.as_deref() == Some("./b.png")
                && r.link_kind == FfiMdLinkKind::LocalFile));
            assert!(runs.iter().any(|r| r.text == "doc"
                && r.link.as_deref() == Some("docs/spec.md#L10-L20")
                && r.link_kind == FfiMdLinkKind::LocalFile));
            assert!(runs.iter().any(|r| r.text == "web"
                && r.link.as_deref() == Some("https://example.com")
                && r.link_kind == FfiMdLinkKind::External));
            assert!(runs
                .iter()
                .any(|r| r.text == "see " && r.link.is_none() && r.link_kind == FfiMdLinkKind::None));
        }
        other => panic!("expected Paragraph, got {other:?}"),
    }

    match &doc.blocks[doc.root[2] as usize] {
        FfiMdBlock::Paragraph { runs } => {
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].text, "[ext]");
            assert_eq!(runs[0].link.as_deref(), Some("https://example.com/c.png"));
            assert_eq!(runs[0].link_kind, FfiMdLinkKind::External);
        }
        other => panic!("expected Paragraph for external image, got {other:?}"),
    }

    assert_eq!(
        parse_file_link_target("file:///repo/a.rs#L42".into()),
        FfiFileLinkTarget {
            raw_path: "file:///repo/a.rs".into(),
            line_start: Some(42),
            line_end: None,
        }
    );
    assert_eq!(
        parse_file_link_target(r"C:\repo\src\main.rs:10-20".into()),
        FfiFileLinkTarget {
            raw_path: r"C:\repo\src\main.rs".into(),
            line_start: Some(10),
            line_end: Some(20),
        }
    );
    assert_eq!(
        parse_file_link_target("docs/设计 #1/截图 01.png".into()),
        FfiFileLinkTarget {
            raw_path: "docs/设计 #1/截图 01.png".into(),
            line_start: None,
            line_end: None,
        }
    );

    let engine = TermEngine::new(40, 4, 100);
    engine.write(b"\x1b]8;;file:///tmp/report.html\x1b\\R\x1b]8;;\x1b\\".to_vec());
    engine.write(b"\x1b]8;;file://localhost/tmp/a.png\x1b\\L\x1b]8;;\x1b\\".to_vec());
    engine.write(b"\x1b]8;;file://evil.com/share\x1b\\X\x1b]8;;\x1b\\".to_vec());
    engine.write(b"\x1b]8;;javascript:alert(1)\x1b\\J\x1b]8;;\x1b\\".to_vec());
    assert_eq!(
        engine.hyperlink_at(0, 0).as_deref(),
        Some("file:///tmp/report.html")
    );
    assert_eq!(
        engine.hyperlink_at(1, 0).as_deref(),
        Some("file://localhost/tmp/a.png")
    );
    assert_eq!(engine.hyperlink_at(2, 0), None);
    assert_eq!(engine.hyperlink_at(3, 0), None);
}

#[test]
fn normalizes_manual_file_input_and_soft_wrap_over_ffi() {
    let wrapped = "│ /Users/hiro/very/long/re │\r\n│ port.html                │";
    assert_eq!(
        join_soft_wrapped_path_input(wrapped.into()),
        "/Users/hiro/very/long/report.html"
    );

    assert_eq!(
        normalize_manual_file_input("查看 `/tmp/src/main.rs`:42:8。".into(), "linux".into()),
        vec![FfiFileLinkTarget {
            raw_path: "/tmp/src/main.rs".into(),
            line_start: Some(42),
            line_end: None,
        }]
    );

    assert_eq!(
        normalize_manual_file_input(r"C:\Program Files\App\out.png (240KB)".into(), "windows".into()),
        vec![
            FfiFileLinkTarget {
                raw_path: r"C:\Program Files\App\out.png (240KB)".into(),
                line_start: None,
                line_end: None,
            },
            FfiFileLinkTarget {
                raw_path: r"C:\Program Files\App\out.png".into(),
                line_start: None,
                line_end: None,
            },
        ]
    );

    assert!(
        normalize_manual_file_input("https://evil.com/a.html".into(), "linux".into()).is_empty()
    );
}
