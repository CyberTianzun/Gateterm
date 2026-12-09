//! HTTP 路由处理：`/api/files/{meta,content,preview}` 与 `/preview/{ticket}/{*rel_path}`。

use std::fmt::Write as _;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::app::{bearer_ok, AppState};
use crate::config::FilesConfig;

use super::classify::{classify_file, mime_for_preview_path, FileKind};
use super::path::{is_within_allowed_roots, map_io_err, resolve_file_path, scope_root_for_preview};
use super::tickets::MAX_LIFETIME;
use super::FileError;

const HEAD_READ_BYTES: u64 = 8 * 1024;
const HEADER_FILE_PATH: HeaderName = HeaderName::from_static("x-gateterm-file-path");
const HEADER_FILE_KIND: HeaderName = HeaderName::from_static("x-gateterm-file-kind");
const SVG_CSP: &str = "default-src 'none'; sandbox";
const HTML_FRAME_ANCESTORS_CSP: &str = "frame-ancestors 'self'";

#[derive(Debug, Deserialize)]
pub struct FileQuery {
    pub path: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub base_file: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PreviewRequest {
    pub path: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub base_file: Option<String>,
}

#[derive(Debug, Serialize)]
struct FileMetaResponse {
    path: String,
    name: String,
    kind: FileKind,
    mime: &'static str,
    size: u64,
    modified_at: Option<u64>,
    previewable: bool,
    reason: Option<&'static str>,
}

#[derive(Debug, Serialize)]
struct PreviewResponse {
    ticket: String,
    entry_url: String,
    path: String,
    name: String,
    kind: FileKind,
    expires_in_secs: u64,
}

fn json_error(
    status: StatusCode,
    code: &'static str,
    message: impl Into<String>,
    limit: Option<u64>,
) -> Response {
    let body = match limit {
        Some(limit) => serde_json::json!({
            "error": code,
            "message": message.into(),
            "limit": limit,
        }),
        None => serde_json::json!({
            "error": code,
            "message": message.into(),
        }),
    };
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn file_error_response(err: FileError) -> Response {
    let (status, code, limit) = match &err {
        FileError::Disabled => (StatusCode::FORBIDDEN, "disabled", None),
        FileError::InvalidPath(_) => (StatusCode::BAD_REQUEST, "invalid_path", None),
        FileError::RemoteHostRejected => (StatusCode::BAD_REQUEST, "remote_host_rejected", None),
        FileError::MissingBaseDir => (StatusCode::BAD_REQUEST, "missing_base_dir", None),
        FileError::NotFound => (StatusCode::NOT_FOUND, "not_found", None),
        FileError::IsDirectory => (StatusCode::BAD_REQUEST, "is_directory", None),
        FileError::NotAFile => (StatusCode::BAD_REQUEST, "not_a_file", None),
        FileError::OutsideAllowedRoots => (StatusCode::FORBIDDEN, "outside_allowed_roots", None),
        FileError::PermissionDenied => (StatusCode::FORBIDDEN, "permission_denied", None),
        FileError::TooLarge { limit } => (StatusCode::PAYLOAD_TOO_LARGE, "too_large", Some(*limit)),
        FileError::BinaryNotContent => (StatusCode::UNSUPPORTED_MEDIA_TYPE, "binary", None),
        FileError::Io(_) => (StatusCode::INTERNAL_SERVER_ERROR, "io_error", None),
    };
    json_error(status, code, err.to_string(), limit)
}

fn api_guard(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    if !bearer_ok(headers, &state.token) {
        return Some(json_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "unauthorized",
            None,
        ));
    }
    if !state.files.enabled {
        return Some(file_error_response(FileError::Disabled));
    }
    None
}

fn display_canonical_path(canonical: &Path) -> String {
    let raw = canonical.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            let bytes = stripped.as_bytes();
            if bytes.len() >= 3
                && bytes.len() < 248
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && bytes[2] == b'\\'
            {
                return stripped.to_string();
            }
        }
    }
    raw.into_owned()
}

fn file_name_string(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| {
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
}

fn percent_encode_header_path(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/' | b':') {
            out.push(b as char);
        } else {
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

fn percent_encode_path_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for &b in segment.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

fn read_head_and_meta(canonical: &Path) -> Result<(File, std::fs::Metadata, Vec<u8>), FileError> {
    let mut file = File::open(canonical).map_err(map_io_err)?;
    let meta = file.metadata().map_err(map_io_err)?;
    if meta.is_dir() {
        return Err(FileError::IsDirectory);
    }
    if !meta.is_file() {
        return Err(FileError::NotAFile);
    }
    let mut head = Vec::with_capacity((meta.len().min(HEAD_READ_BYTES)) as usize);
    (&mut file)
        .take(HEAD_READ_BYTES)
        .read_to_end(&mut head)
        .map_err(map_io_err)?;
    Ok((file, meta, head))
}

fn size_limit_for_kind(kind: FileKind, cfg: &FilesConfig) -> Option<u64> {
    match kind {
        FileKind::Binary => None,
        FileKind::Markdown | FileKind::Text => Some(cfg.max_text_bytes),
        FileKind::Image | FileKind::Html => Some(cfg.max_file_bytes),
    }
}

fn read_remaining_bounded(
    file: &mut File,
    mut buf: Vec<u8>,
    limit: u64,
) -> Result<Vec<u8>, FileError> {
    let already = buf.len() as u64;
    if already > limit {
        return Err(FileError::TooLarge { limit });
    }
    let remaining_plus_one = (limit - already).saturating_add(1);
    file.take(remaining_plus_one)
        .read_to_end(&mut buf)
        .map_err(map_io_err)?;
    if buf.len() as u64 > limit {
        return Err(FileError::TooLarge { limit });
    }
    Ok(buf)
}

fn encode_relative_preview_path(canonical_file: &Path, scope_root: &Path) -> String {
    if let Ok(rel) = canonical_file.strip_prefix(scope_root) {
        let segments: Vec<String> = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(seg) => {
                    Some(percent_encode_path_segment(&seg.to_string_lossy()))
                }
                _ => None,
            })
            .collect();
        if !segments.is_empty() {
            return segments.join("/");
        }
    }
    percent_encode_path_segment(&file_name_string(canonical_file))
}

fn parse_preview_rel_segments(rel_path: &str) -> Result<Vec<String>, ()> {
    if rel_path.is_empty() {
        return Err(());
    }
    if rel_path.bytes().any(|b| b <= 0x1f || b == 0x7f) {
        return Err(());
    }
    if rel_path.contains('\\') {
        return Err(());
    }
    let mut segments = Vec::new();
    for seg in rel_path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains(':') {
            return Err(());
        }
        segments.push(seg.to_string());
    }
    if segments.is_empty() {
        return Err(());
    }
    Ok(segments)
}

fn matches_single_file_segment(segments: &[String], only_file: &Path) -> bool {
    if segments.len() != 1 {
        return false;
    }
    let Some(expected) = only_file.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    #[cfg(windows)]
    {
        segments[0].eq_ignore_ascii_case(expected)
    }
    #[cfg(not(windows))]
    {
        segments[0] == expected
    }
}

fn preview_status(status: StatusCode) -> Response {
    (
        status,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        ],
    )
        .into_response()
}

/// `GET /api/files/meta?path=...&cwd=...&base_file=...`
pub async fn meta(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<FileQuery>, QueryRejection>,
) -> Response {
    if let Some(resp) = api_guard(&state, &headers) {
        return resp;
    }
    let Query(q) = match query {
        Ok(q) => q,
        Err(err) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "invalid_path",
                err.body_text(),
                None,
            );
        }
    };
    let cfg = state.files.clone();
    match tokio::task::spawn_blocking(move || -> Result<FileMetaResponse, FileError> {
        let canonical = resolve_file_path(&q.path, q.cwd.as_deref(), q.base_file.as_deref(), &cfg)?;
        let (_file, meta, head) = read_head_and_meta(&canonical)?;
        let class = classify_file(&canonical, &head);
        let size = meta.len();
        let modified_at = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        let (previewable, reason) = match size_limit_for_kind(class.kind, &cfg) {
            None => (false, Some("binary")),
            Some(limit) if size > limit => (false, Some("too_large")),
            Some(_) => (true, None),
        };
        Ok(FileMetaResponse {
            path: display_canonical_path(&canonical),
            name: file_name_string(&canonical),
            kind: class.kind,
            mime: class.mime,
            size,
            modified_at,
            previewable,
            reason,
        })
    })
    .await
    {
        Ok(Ok(payload)) => (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Json(payload),
        )
            .into_response(),
        Ok(Err(err)) => file_error_response(err),
        Err(_) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "io_error",
            "file metadata task panicked",
            None,
        ),
    }
}

struct ContentPayload {
    bytes: Vec<u8>,
    mime: &'static str,
    kind: FileKind,
    is_svg: bool,
    display_path: String,
}

/// `GET /api/files/content?path=...&cwd=...&base_file=...`
pub async fn content(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<FileQuery>, QueryRejection>,
) -> Response {
    if let Some(resp) = api_guard(&state, &headers) {
        return resp;
    }
    let Query(q) = match query {
        Ok(q) => q,
        Err(err) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "invalid_path",
                err.body_text(),
                None,
            );
        }
    };
    let cfg = state.files.clone();
    match tokio::task::spawn_blocking(move || -> Result<ContentPayload, FileError> {
        let canonical = resolve_file_path(&q.path, q.cwd.as_deref(), q.base_file.as_deref(), &cfg)?;
        let (mut file, meta, head) = read_head_and_meta(&canonical)?;
        let class = classify_file(&canonical, &head);
        let Some(limit) = size_limit_for_kind(class.kind, &cfg) else {
            return Err(FileError::BinaryNotContent);
        };
        if meta.len() > limit {
            return Err(FileError::TooLarge { limit });
        }
        let mut bytes = read_remaining_bounded(&mut file, head, limit)?;
        if matches!(
            class.kind,
            FileKind::Markdown | FileKind::Text | FileKind::Html
        ) && std::str::from_utf8(&bytes).is_err()
        {
            bytes = String::from_utf8_lossy(&bytes).into_owned().into_bytes();
        }
        Ok(ContentPayload {
            bytes,
            mime: class.mime,
            kind: class.kind,
            is_svg: class.is_svg,
            display_path: display_canonical_path(&canonical),
        })
    })
    .await
    {
        Ok(Ok(payload)) => {
            let mut resp = Response::new(Body::from(payload.bytes));
            *resp.status_mut() = StatusCode::OK;
            let h = resp.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static(payload.mime));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            h.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            let encoded_path = percent_encode_header_path(&payload.display_path);
            if let Ok(val) = HeaderValue::from_str(&encoded_path) {
                h.insert(HEADER_FILE_PATH, val);
            }
            h.insert(
                HEADER_FILE_KIND,
                HeaderValue::from_static(payload.kind.as_str()),
            );
            if payload.is_svg {
                h.insert(
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static(SVG_CSP),
                );
            }
            resp
        }
        Ok(Err(err)) => file_error_response(err),
        Err(_) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "io_error",
            "file content task panicked",
            None,
        ),
    }
}

/// `POST /api/files/preview`
pub async fn create_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<PreviewRequest>, JsonRejection>,
) -> Response {
    if let Some(resp) = api_guard(&state, &headers) {
        return resp;
    }
    let Json(req) = match body {
        Ok(b) => b,
        Err(err) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                err.body_text(),
                None,
            );
        }
    };
    let cfg = state.files.clone();
    let tickets = state.preview_tickets.clone();
    match tokio::task::spawn_blocking(move || -> Result<PreviewResponse, FileError> {
        let canonical =
            resolve_file_path(&req.path, req.cwd.as_deref(), req.base_file.as_deref(), &cfg)?;
        let (_file, meta, head) = read_head_and_meta(&canonical)?;
        if meta.len() > cfg.max_file_bytes {
            return Err(FileError::TooLarge {
                limit: cfg.max_file_bytes,
            });
        }
        let class = classify_file(&canonical, &head);
        let (scope_root, single_file) = scope_root_for_preview(&canonical, req.cwd.as_deref());
        let encoded_rel = encode_relative_preview_path(&canonical, &scope_root);
        let ttl = Duration::from_secs(cfg.preview_ttl_secs);
        let ticket = tickets.issue_with_ttl(scope_root, single_file, ttl);
        let entry_url = format!("/preview/{ticket}/{encoded_rel}");
        Ok(PreviewResponse {
            ticket,
            entry_url,
            path: display_canonical_path(&canonical),
            name: file_name_string(&canonical),
            kind: class.kind,
            expires_in_secs: cfg.preview_ttl_secs.min(MAX_LIFETIME.as_secs()),
        })
    })
    .await
    {
        Ok(Ok(payload)) => (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Json(payload),
        )
            .into_response(),
        Ok(Err(err)) => file_error_response(err),
        Err(_) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "io_error",
            "preview ticket task panicked",
            None,
        ),
    }
}

/// Fallback handler for `/preview` and `/preview/{ticket}` so malformed or normalized
/// traversal URLs under `/preview` never fall through to the SPA `static_handler`.
pub async fn preview_not_found() -> Response {
    preview_status(StatusCode::NOT_FOUND)
}

/// `GET /preview/{ticket}/{*rel_path}`
pub async fn serve_preview(
    State(state): State<AppState>,
    params: Result<AxumPath<(String, String)>, PathRejection>,
) -> Response {
    if !state.files.enabled {
        return preview_status(StatusCode::NOT_FOUND);
    }
    let AxumPath((ticket, rel_path)) = match params {
        Ok(p) => p,
        Err(_) => return preview_status(StatusCode::FORBIDDEN),
    };
    let ttl = Duration::from_secs(state.files.preview_ttl_secs);
    let Some(scope) = state.preview_tickets.resolve(&ticket, ttl) else {
        return preview_status(StatusCode::NOT_FOUND);
    };
    let Ok(segments) = parse_preview_rel_segments(&rel_path) else {
        return preview_status(StatusCode::FORBIDDEN);
    };
    if let Some(ref only_file) = scope.single_file
        && !matches_single_file_segment(&segments, only_file)
    {
        return preview_status(StatusCode::FORBIDDEN);
    }

    let cfg = state.files.clone();
    match tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, &'static str), StatusCode> {
        let mut candidate: PathBuf = scope.scope_root.clone();
        for seg in segments {
            candidate.push(seg);
        }
        let canonical_target = match std::fs::canonicalize(&candidate) {
            Ok(p) => p,
            Err(err) => {
                return Err(match err.kind() {
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => {
                        StatusCode::NOT_FOUND
                    }
                    std::io::ErrorKind::PermissionDenied
                    | std::io::ErrorKind::InvalidInput
                    | std::io::ErrorKind::InvalidFilename => StatusCode::FORBIDDEN,
                    _ => StatusCode::INTERNAL_SERVER_ERROR,
                });
            }
        };
        if !canonical_target.starts_with(&scope.scope_root) {
            return Err(StatusCode::FORBIDDEN);
        }
        if let Some(ref only_file) = scope.single_file
            && &canonical_target != only_file
        {
            return Err(StatusCode::FORBIDDEN);
        }
        if !is_within_allowed_roots(&canonical_target, &cfg) {
            return Err(StatusCode::FORBIDDEN);
        }

        // Pre-open metadata check rejects directories and special files (such as Unix FIFOs
        // that would block indefinitely on `File::open`) before opening the descriptor.
        let pre_meta = std::fs::metadata(&canonical_target).map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
            std::io::ErrorKind::PermissionDenied => StatusCode::FORBIDDEN,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        })?;
        if pre_meta.is_dir() || !pre_meta.is_file() {
            return Err(StatusCode::FORBIDDEN);
        }
        if pre_meta.len() > cfg.max_file_bytes {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }

        let mut file = File::open(&canonical_target).map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
            std::io::ErrorKind::PermissionDenied => StatusCode::FORBIDDEN,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        })?;
        let meta = file.metadata().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if meta.is_dir() || !meta.is_file() {
            return Err(StatusCode::FORBIDDEN);
        }
        if meta.len() > cfg.max_file_bytes {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }

        let mut buf = Vec::with_capacity(meta.len().min(64 * 1024) as usize);
        let read_cap = cfg.max_file_bytes.saturating_add(1);
        (&mut file)
            .take(read_cap)
            .read_to_end(&mut buf)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if buf.len() as u64 > cfg.max_file_bytes {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }

        let mime = mime_for_preview_path(&canonical_target);
        Ok((buf, mime))
    })
    .await
    {
        Ok(Ok((bytes, mime))) => {
            let mut resp = Response::new(Body::from(bytes));
            *resp.status_mut() = StatusCode::OK;
            let h = resp.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            h.insert(
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            );
            h.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            h.insert(
                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                HeaderValue::from_static("*"),
            );
            if mime.starts_with("text/html") || mime.starts_with("application/xhtml+xml") {
                h.insert(
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static(HTML_FRAME_ANCESTORS_CSP),
                );
            } else if mime == "image/svg+xml" {
                h.insert(
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static(SVG_CSP),
                );
            }
            resp
        }
        Ok(Err(status)) => preview_status(status),
        Err(_) => preview_status(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_rel_segment_validator_blocks_escapes_and_allows_normal_paths() {
        assert_eq!(
            parse_preview_rel_segments("docs/report.html").unwrap(),
            vec!["docs", "report.html"]
        );
        assert_eq!(
            parse_preview_rel_segments("docs/设计 #1/报告 01.html").unwrap(),
            vec!["docs", "设计 #1", "报告 01.html"]
        );
        for bad in [
            "",
            "/",
            "/abs.html",
            "docs/",
            "docs//a.html",
            ".",
            "..",
            "../outside.txt",
            "docs/../../outside.txt",
            "docs/./a.html",
            r"docs\a.html",
            r"..\outside.txt",
            "C:/Windows/win.ini",
            "docs/file.txt:stream",
            "docs/a\0b.html",
            "docs/a\nb.html",
            "docs/a\x7fb.html",
        ] {
            assert!(
                parse_preview_rel_segments(bad).is_err(),
                "expected invalid rel_path to be rejected: {bad:?}"
            );
        }
    }

    #[test]
    fn percent_encoding_preserves_ascii_structure_and_encodes_special_chars() {
        assert_eq!(
            percent_encode_path_segment("设计 #1"),
            "%E8%AE%BE%E8%AE%A1%20%231"
        );
        assert_eq!(
            percent_encode_header_path("/srv/设计 #1/a.md"),
            "/srv/%E8%AE%BE%E8%AE%A1%20%231/a.md"
        );
    }

    #[test]
    fn single_file_segment_matcher_allows_only_exact_single_segment() {
        let only = Path::new("/report.html");
        assert!(matches_single_file_segment(&["report.html".into()], only));
        assert!(!matches_single_file_segment(&["other.html".into()], only));
        assert!(!matches_single_file_segment(
            &["sub".into(), "report.html".into()],
            only
        ));
        assert!(!matches_single_file_segment(&[], only));

        #[cfg(windows)]
        assert!(matches_single_file_segment(&["REPORT.HTML".into()], only));
        #[cfg(not(windows))]
        assert!(!matches_single_file_segment(&["REPORT.HTML".into()], only));
    }

    #[tokio::test]
    async fn single_file_guarded_ticket_prevents_existence_oracle_and_sets_cors_headers() {
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let allowed = dir.path().join("allowed.html");
        let existing_secret = dir.path().join("existing_secret.txt");
        let sub_dir = dir.path().join("sub");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let nested_same_name = sub_dir.join("allowed.html");
        std::fs::write(&allowed, "<h1>allowed</h1>").unwrap();
        std::fs::write(&existing_secret, "secret").unwrap();
        std::fs::write(&nested_same_name, "<h1>nested</h1>").unwrap();

        let canonical_dir = std::fs::canonicalize(dir.path()).unwrap();
        let canonical_allowed = std::fs::canonicalize(&allowed).unwrap();

        let tickets = Arc::new(crate::files::tickets::PreviewTicketStore::new());
        let ticket = tickets.issue(canonical_dir, Some(canonical_allowed));
        let state = AppState {
            manager: crate::session::manager::SessionManager::new(1 << 20, Default::default()),
            token: "tok".into(),
            launchers: Arc::new(Vec::new()),
            listen_port: 0,
            agents: Default::default(),
            agent_sessions: Arc::new(crate::agent::store::AgentSessionStore::new()),
            cloud: Default::default(),
            web_title: Default::default(),
            mcp: Default::default(),
            files: FilesConfig::default(),
            preview_tickets: tickets,
        };

        let ok_resp = serve_preview(
            State(state.clone()),
            Ok(AxumPath((ticket.clone(), "allowed.html".into()))),
        )
        .await;
        assert_eq!(ok_resp.status(), StatusCode::OK);

        // Both an existing sibling file, a non-existent path, and a nested file with the same
        // basename must all uniformly return 403 Forbidden (no 403-vs-404 existence oracle)
        // with full preview security + CORS headers.
        for probe in [
            "existing_secret.txt",
            "definitely_does_not_exist.txt",
            "sub/allowed.html",
        ] {
            let resp = serve_preview(
                State(state.clone()),
                Ok(AxumPath((ticket.clone(), probe.into()))),
            )
            .await;
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "single_file guard must uniformly return 403 for {probe}"
            );
            assert_eq!(
                resp.headers()
                    .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                    .and_then(|v| v.to_str().ok()),
                Some("*")
            );
            assert_eq!(
                resp.headers()
                    .get(header::CACHE_CONTROL)
                    .and_then(|v| v.to_str().ok()),
                Some("no-store")
            );
            assert_eq!(
                resp.headers()
                    .get(header::REFERRER_POLICY)
                    .and_then(|v| v.to_str().ok()),
                Some("no-referrer")
            );
            assert_eq!(
                resp.headers()
                    .get(header::X_CONTENT_TYPE_OPTIONS)
                    .and_then(|v| v.to_str().ok()),
                Some("nosniff")
            );
        }
    }
}
