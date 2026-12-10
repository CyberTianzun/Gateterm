//! Modal remote file, image, Markdown, code/text, and HTML (`gpui-webview`) viewer.
//!
//! Security & platform invariants:
//! - Default Linux builds compile ZERO `gpui-webview` / `wry` / `webkit2gtk` code:
//!   all `gpui_webview::*` and `wry::*` usages are strictly gated behind
//!   `#[cfg(any(windows, target_os = "macos", all(target_os = "linux", feature = "linux-webview")))]`.
//! - `is_preview_nav_allowed(url, server_origin, ticket)` restricts embedded HTML navigation
//!   strictly to `{server_origin}/preview/{ticket}/...`; rejected safe external `http(s)://`/`mailto:`
//!   URLs open via `open::that_detached` while unsafe schemes (`file://`, `javascript:`, etc.) are blocked.
//! - Refreshing an HTML entry ALWAYS drops the previous WebView / ticket and calls
//!   `POST /api/files/preview` to mint a fresh ticket.
//! - Switching entries, refreshing, switching to HTML source, or closing the modal hides and drops
//!   the `Entity<gpui_webview::WebView>` immediately so no native child view lingers.

use std::rc::Rc;
use std::sync::Arc;

use gateterm_client_core::markdown::{MdDocument, parse_markdown};
#[cfg(any(
    windows,
    target_os = "macos",
    all(target_os = "linux", feature = "linux-webview")
))]
use gpui::{AppContext as _, Entity};
use gpui::{
    AnyElement, App, ClipboardItem, Context, FocusHandle, FontWeight, ImageSource,
    InteractiveElement as _, IntoElement, KeyDownEvent, ListHorizontalSizingBehavior, MouseButton,
    ObjectFit, ParentElement as _, RenderImage, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, UniformListScrollHandle,
    Window, div, img, px, uniform_list,
};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    h_flex,
    scroll::{ScrollableElement as _, ScrollbarAxis},
    spinner::Spinner,
    v_flex,
};
use url::Url;

use super::app::GatetermWorkbench;
use super::markdown::{
    MarkdownRenderContext, OpenFileCallback, RequestInlineImageCallback, decode_render_image,
    is_safe_external_open_url, render_markdown_document,
};
use crate::client::api::{
    FileApiError, FileKind, FileMetaResponse, FilePreviewResponse, GateHttpClient,
};
use crate::i18n::{Locale, format_bytes};

const MIN_IMAGE_ZOOM: f32 = 0.1;
const MAX_IMAGE_ZOOM: f32 = 8.0;
const IMAGE_ZOOM_STEP: f32 = 1.25;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileViewerRequest {
    pub server_id: String,
    pub raw_path: String,
    pub base_cwd: Option<String>,
    pub base_file: Option<String>,
    pub line_start: Option<u32>,
    pub line_end: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileViewerEntry {
    pub request: FileViewerRequest,
    pub canonical_path: Option<String>,
    pub name: Option<String>,
    pub kind: Option<FileKind>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ImageZoomMode {
    Fit,
    Scale(f32),
}

impl ImageZoomMode {
    pub fn step(self, fit_scale: f32, zoom_in: bool) -> Self {
        let base = match self {
            Self::Fit => fit_scale.clamp(MIN_IMAGE_ZOOM, MAX_IMAGE_ZOOM),
            Self::Scale(s) => s,
        };
        let next = if zoom_in {
            base * IMAGE_ZOOM_STEP
        } else {
            base / IMAGE_ZOOM_STEP
        };
        Self::Scale(next.clamp(MIN_IMAGE_ZOOM, MAX_IMAGE_ZOOM))
    }
}

/// Async payload returned by [`load_file_viewer_payload`] before UI-thread decoding / WebView creation.
#[derive(Debug, Clone)]
pub enum LoadedFilePayload {
    Unsupported {
        meta: FileMetaResponse,
    },
    Html {
        meta: FileMetaResponse,
        preview: FilePreviewResponse,
        full_url: String,
        server_origin: String,
    },
    Image {
        meta: FileMetaResponse,
        bytes: Vec<u8>,
        content_type: String,
    },
    Markdown {
        meta: FileMetaResponse,
        source: String,
    },
    Text {
        meta: FileMetaResponse,
        text: String,
    },
}

pub enum FileViewerBody {
    Loading,
    Image {
        render_image: Arc<RenderImage>,
        natural_width: f32,
        natural_height: f32,
        zoom: ImageZoomMode,
    },
    Markdown {
        doc: MdDocument,
        canonical_path: String,
    },
    Text {
        lines: Arc<Vec<String>>,
        widest_line_idx: Option<usize>,
        line_start: Option<u32>,
        line_end: Option<u32>,
        is_html_source: bool,
    },
    Html {
        ticket: String,
        entry_url: String,
        full_url: String,
        server_origin: String,
        #[cfg(any(
            windows,
            target_os = "macos",
            all(target_os = "linux", feature = "linux-webview")
        ))]
        webview: Option<Entity<gpui_webview::WebView>>,
        webview_error: Option<String>,
    },
    Unsupported {
        message: String,
        meta_summary: String,
        path_display: String,
    },
    Error {
        error: FileApiError,
        path_display: String,
    },
}

pub struct FileViewerModalState {
    pub open: bool,
    pub history: Vec<FileViewerEntry>,
    pub load_generation: u64,
    pub body: FileViewerBody,
    pub meta: Option<FileMetaResponse>,
    pub path_copied: bool,
    pub pointer_started_on_backdrop: bool,
    pub text_scroll_handle: UniformListScrollHandle,
    pub focus_handle: Option<FocusHandle>,
}

impl Default for FileViewerModalState {
    fn default() -> Self {
        Self {
            open: false,
            history: Vec::new(),
            load_generation: 0,
            body: FileViewerBody::Loading,
            meta: None,
            path_copied: false,
            pointer_started_on_backdrop: false,
            text_scroll_handle: UniformListScrollHandle::new(),
            focus_handle: None,
        }
    }
}

impl FileViewerModalState {
    pub fn with_focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus_handle = Some(handle);
        self
    }

    pub fn can_go_back(&self) -> bool {
        self.history.len() > 1
    }

    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    pub fn current_entry(&self) -> Option<&FileViewerEntry> {
        self.history.last()
    }

    pub fn active_html_ticket(&self) -> Option<&str> {
        match &self.body {
            FileViewerBody::Html { ticket, .. } => Some(ticket.as_str()),
            _ => None,
        }
    }

    /// Immediately hides and drops any mounted native `gpui_webview::WebView` entity so the
    /// OS child window disappears without waiting for GC.
    pub fn hide_and_drop_webview(&mut self, cx: &mut App) {
        #[cfg(any(
            windows,
            target_os = "macos",
            all(target_os = "linux", feature = "linux-webview")
        ))]
        if let FileViewerBody::Html { webview, .. } = &mut self.body
            && let Some(wv) = webview.take()
        {
            wv.update(cx, |w, _| w.hide());
            drop(wv);
        }
        #[cfg(not(any(
            windows,
            target_os = "macos",
            all(target_os = "linux", feature = "linux-webview")
        )))]
        let _ = cx;
    }

    /// Opens a file request (or pushes a nested hop onto the history stack if already open).
    /// When navigating inside an already-open modal, inherits the active file's canonical path
    /// as `base_file` (when `req.base_file` is `None`) and preserves `base_cwd`.
    pub fn open_request(&mut self, mut req: FileViewerRequest) -> (u64, FileViewerRequest) {
        let was_open = self.open;
        if was_open {
            if let Some(current) = self.history.last() {
                if req.base_file.is_none() {
                    req.base_file = current
                        .canonical_path
                        .clone()
                        .or_else(|| current.request.base_file.clone());
                }
                if req.base_cwd.is_none() {
                    req.base_cwd = current.request.base_cwd.clone();
                }
            }
        } else {
            self.open = true;
            self.history.clear();
        }

        self.load_generation = self.load_generation.wrapping_add(1);
        self.meta = None;
        self.body = FileViewerBody::Loading;
        self.path_copied = false;
        self.pointer_started_on_backdrop = false;
        self.text_scroll_handle = UniformListScrollHandle::new();

        self.history.push(FileViewerEntry {
            request: req.clone(),
            canonical_path: None,
            name: None,
            kind: None,
        });
        (self.load_generation, req)
    }

    /// Pops the current entry and returns `(new_generation, previous_request)` restoring the
    /// previous document's `base_file`, `base_cwd`, and line anchor range.
    pub fn go_back(&mut self) -> Option<(u64, FileViewerRequest)> {
        if self.history.len() <= 1 {
            return None;
        }
        self.history.pop();
        let prev_req = self.history.last()?.request.clone();
        self.load_generation = self.load_generation.wrapping_add(1);
        self.meta = None;
        self.body = FileViewerBody::Loading;
        self.path_copied = false;
        self.text_scroll_handle = UniformListScrollHandle::new();
        Some((self.load_generation, prev_req))
    }

    /// Begins a refresh of the active entry, immediately clearing any existing HTML preview
    /// ticket / WebView and incrementing `load_generation`.
    pub fn begin_refresh(&mut self) -> Option<(u64, FileViewerRequest)> {
        if !self.open {
            return None;
        }
        let req = self.history.last()?.request.clone();
        self.load_generation = self.load_generation.wrapping_add(1);
        self.body = FileViewerBody::Loading;
        self.path_copied = false;
        self.text_scroll_handle = UniformListScrollHandle::new();
        Some((self.load_generation, req))
    }

    /// Closes the modal, clears navigation history, drops any WebView/image state, and
    /// bumps `load_generation` so in-flight async loads are ignored.
    pub fn close(&mut self) {
        self.open = false;
        self.load_generation = self.load_generation.wrapping_add(1);
        self.history.clear();
        self.meta = None;
        self.body = FileViewerBody::Loading;
        self.path_copied = false;
        self.pointer_started_on_backdrop = false;
        self.text_scroll_handle = UniformListScrollHandle::new();
    }

    /// Records resolved metadata onto the active history entry when `generation` matches.
    pub fn record_loaded_meta(
        &mut self,
        generation: u64,
        canonical_path: String,
        name: String,
        kind: FileKind,
    ) {
        if !self.open || generation != self.load_generation {
            return;
        }
        if let Some(entry) = self.history.last_mut() {
            entry.canonical_path = Some(canonical_path);
            entry.name = Some(name);
            entry.kind = Some(kind);
        }
    }

    /// Applies an HTML [`LoadedFilePayload`] to state (leaving native WebView creation for the UI pass).
    pub fn apply_loaded_html(&mut self, generation: u64, payload: LoadedFilePayload) {
        if !self.open || generation != self.load_generation {
            return;
        }
        if let LoadedFilePayload::Html {
            meta,
            preview,
            full_url,
            server_origin,
        } = payload
        {
            self.record_loaded_meta(generation, meta.path.clone(), meta.name.clone(), meta.kind);
            self.meta = Some(meta);
            self.body = FileViewerBody::Html {
                ticket: preview.ticket,
                entry_url: preview.entry_url,
                full_url,
                server_origin,
                #[cfg(any(
                    windows,
                    target_os = "macos",
                    all(target_os = "linux", feature = "linux-webview")
                ))]
                webview: None,
                webview_error: None,
            };
        }
    }

    /// Applies a loaded payload on the UI thread (decoding images, parsing Markdown, scrolling to lines).
    pub fn apply_loaded_payload(
        &mut self,
        generation: u64,
        payload: LoadedFilePayload,
        locale: Locale,
        cx: &App,
    ) {
        if !self.open || generation != self.load_generation {
            return;
        }
        let line_start = self.current_entry().and_then(|e| e.request.line_start);
        let line_end = self.current_entry().and_then(|e| e.request.line_end);

        match payload {
            LoadedFilePayload::Unsupported { meta } => {
                self.record_loaded_meta(
                    generation,
                    meta.path.clone(),
                    meta.name.clone(),
                    meta.kind,
                );
                let is_too_large = meta.reason.as_deref() == Some("too_large");
                let message = if is_too_large {
                    locale
                        .t(
                            "文件过大，超出服务端在线预览上限。",
                            "File is too large for inline preview.",
                        )
                        .to_string()
                } else {
                    locale
                        .t(
                            "暂不支持在线预览此二进制文件。",
                            "Inline preview is not supported for this binary file.",
                        )
                        .to_string()
                };
                let meta_summary = format!("{} · {}", format_bytes(meta.size), meta.mime);
                let path_display = meta.path.clone();
                self.meta = Some(meta);
                self.body = FileViewerBody::Unsupported {
                    message,
                    meta_summary,
                    path_display,
                };
            }
            payload @ LoadedFilePayload::Html { .. } => {
                self.apply_loaded_html(generation, payload);
            }
            LoadedFilePayload::Image {
                meta,
                bytes,
                content_type,
            } => {
                self.record_loaded_meta(
                    generation,
                    meta.path.clone(),
                    meta.name.clone(),
                    meta.kind,
                );
                let mime = if content_type.is_empty() {
                    meta.mime.as_str()
                } else {
                    content_type.as_str()
                };
                if let Some((render_image, natural_width, natural_height)) =
                    decode_render_image(mime, &meta.path, &bytes, cx.svg_renderer())
                {
                    self.meta = Some(meta);
                    self.body = FileViewerBody::Image {
                        render_image,
                        natural_width,
                        natural_height,
                        zoom: ImageZoomMode::Fit,
                    };
                } else {
                    let meta_summary = format!("{} · {}", format_bytes(meta.size), meta.mime);
                    let path_display = meta.path.clone();
                    self.meta = Some(meta);
                    self.body = FileViewerBody::Unsupported {
                        message: locale
                            .t(
                                "当前桌面端暂不支持解码此图片格式。",
                                "This image format is not supported by the built-in decoder.",
                            )
                            .to_string(),
                        meta_summary,
                        path_display,
                    };
                }
            }
            LoadedFilePayload::Markdown { meta, source } => {
                self.record_loaded_meta(
                    generation,
                    meta.path.clone(),
                    meta.name.clone(),
                    meta.kind,
                );
                let canonical_path = meta.path.clone();
                let doc = parse_markdown(&source);
                self.meta = Some(meta);
                self.body = FileViewerBody::Markdown {
                    doc,
                    canonical_path,
                };
            }
            LoadedFilePayload::Text { meta, text } => {
                self.record_loaded_meta(
                    generation,
                    meta.path.clone(),
                    meta.name.clone(),
                    meta.kind,
                );
                let lines = split_text_lines(&text);
                let line_count = lines.len();
                let widest_line_idx = widest_line_index(&lines);
                self.meta = Some(meta);
                self.body = FileViewerBody::Text {
                    lines: Arc::new(lines),
                    widest_line_idx,
                    line_start,
                    line_end,
                    is_html_source: false,
                };
                self.scroll_text_to_anchor(line_start, line_count);
            }
        }
    }

    pub fn apply_html_source(&mut self, generation: u64, text: String) {
        if !self.open || generation != self.load_generation {
            return;
        }
        let lines = split_text_lines(&text);
        let widest_line_idx = widest_line_index(&lines);
        self.text_scroll_handle = UniformListScrollHandle::new();
        self.body = FileViewerBody::Text {
            lines: Arc::new(lines),
            widest_line_idx,
            line_start: None,
            line_end: None,
            is_html_source: true,
        };
    }

    pub fn apply_error(&mut self, generation: u64, error: FileApiError) {
        if !self.open || generation != self.load_generation {
            return;
        }
        let path_display = self
            .meta
            .as_ref()
            .map(|m| m.path.clone())
            .or_else(|| self.current_entry().and_then(|e| e.canonical_path.clone()))
            .or_else(|| self.current_entry().map(|e| e.request.raw_path.clone()))
            .unwrap_or_default();
        self.body = FileViewerBody::Error {
            error,
            path_display,
        };
    }

    fn scroll_text_to_anchor(&self, line_start: Option<u32>, line_count: usize) {
        if let Some(start) = line_start
            && start >= 1
            && line_count > 0
        {
            let target_idx = ((start as usize) - 1).min(line_count - 1);
            self.text_scroll_handle
                .scroll_to_item(target_idx, ScrollStrategy::Center);
        }
    }

    /// Lazily constructs the native `gpui_webview::WebView` when displaying an HTML entry on
    /// a platform/session where `can_embed_webview()` is true. On failure, records `webview_error`
    /// so the fallback card renders without retry loops.
    pub fn ensure_html_webview(&mut self, window: &mut Window, cx: &mut App) {
        #[cfg(any(
            windows,
            target_os = "macos",
            all(target_os = "linux", feature = "linux-webview")
        ))]
        {
            if !self.open || !crate::system::webview::can_embed_webview() {
                return;
            }
            let FileViewerBody::Html {
                ticket,
                full_url,
                server_origin,
                webview,
                webview_error,
                ..
            } = &mut self.body
            else {
                return;
            };
            if webview.is_some() || webview_error.is_some() {
                return;
            }
            if !is_preview_nav_allowed(full_url, server_origin, ticket) {
                *webview_error = Some("invalid preview URL".to_string());
                return;
            }

            let origin_nav = server_origin.clone();
            let ticket_nav = ticket.clone();
            let origin_new_win = server_origin.clone();
            let ticket_new_win = ticket.clone();

            let builder = wry::WebViewBuilder::new()
                .with_url(full_url.as_str())
                .with_incognito(true)
                .with_navigation_handler(move |url| {
                    match classify_preview_navigation(&url, &origin_nav, &ticket_nav) {
                        PreviewNavDecision::AllowInWebView => true,
                        PreviewNavDecision::OpenExternal => {
                            let _ = open::that_detached(&url);
                            false
                        }
                        PreviewNavDecision::Reject => false,
                    }
                })
                .with_new_window_req_handler(move |url, _features| {
                    if classify_preview_navigation(&url, &origin_new_win, &ticket_new_win)
                        == PreviewNavDecision::OpenExternal
                    {
                        let _ = open::that_detached(&url);
                    }
                    wry::NewWindowResponse::Deny
                });

            match gpui_webview::WebView::build(builder, window, cx) {
                Ok(built) => {
                    let entity = cx.new(|_| built);
                    *webview = Some(entity);
                }
                Err(err) => {
                    tracing::warn!(error = %err, "Failed to build embedded WebView for HTML preview");
                    *webview_error = Some(err.to_string());
                }
            }
        }
        #[cfg(not(any(
            windows,
            target_os = "macos",
            all(target_os = "linux", feature = "linux-webview")
        )))]
        {
            let _ = (window, cx);
        }
    }

    pub fn set_image_zoom(&mut self, zoom: ImageZoomMode) {
        if let FileViewerBody::Image { zoom: z, .. } = &mut self.body {
            *z = zoom;
        }
    }

    pub fn step_image_zoom(&mut self, viewport_w: f32, viewport_h: f32, zoom_in: bool) {
        if let FileViewerBody::Image {
            natural_width,
            natural_height,
            zoom,
            ..
        } = &mut self.body
        {
            let fit_scale = (viewport_w / (*natural_width).max(1.0))
                .min(viewport_h / (*natural_height).max(1.0))
                .clamp(MIN_IMAGE_ZOOM, 1.0);
            *zoom = zoom.step(fit_scale, zoom_in);
        }
    }

    pub fn on_backdrop_mouse_down(&mut self) {
        self.pointer_started_on_backdrop = true;
    }

    pub fn on_card_mouse_down(&mut self) {
        self.pointer_started_on_backdrop = false;
    }

    pub fn on_card_mouse_up(&mut self) {
        self.pointer_started_on_backdrop = false;
    }

    /// Returns `true` when the backdrop release represents a direct backdrop click
    /// (not a drag that originated inside the modal card or a child button/webview).
    pub fn on_backdrop_mouse_up(&mut self) -> bool {
        std::mem::take(&mut self.pointer_started_on_backdrop)
    }

    pub fn display_path(&self) -> String {
        self.meta
            .as_ref()
            .map(|m| m.path.clone())
            .or_else(|| self.current_entry().and_then(|e| e.canonical_path.clone()))
            .or_else(|| self.current_entry().map(|e| e.request.raw_path.clone()))
            .unwrap_or_default()
    }

    pub fn display_name(&self, locale: Locale) -> String {
        self.meta
            .as_ref()
            .map(|m| m.name.clone())
            .or_else(|| self.current_entry().and_then(|e| e.name.clone()))
            .or_else(|| {
                self.current_entry()
                    .map(|e| basename_of_path(&e.request.raw_path))
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| locale.t("文件预览", "File Preview").to_string())
    }
}

/// Joins server `base_url` (e.g. `http://127.0.0.1:7683` or `https://host/gateterm`)
/// with a server-returned `entry_url` (e.g. `/preview/<ticket>/docs/report.html`).
pub fn resolve_preview_url(base_url: &str, entry_url: &str) -> String {
    let clean_base = base_url.trim_end_matches('/');
    if entry_url.starts_with('/') {
        format!("{clean_base}{entry_url}")
    } else {
        format!("{clean_base}/{entry_url}")
    }
}

/// Resolves `entry_url` against `server_origin` and verifies it stays strictly within
/// `{server_origin}/preview/{ticket}/...` before loading or launching any HTML preview.
pub fn resolve_validated_preview_url(
    server_origin: &str,
    entry_url: &str,
    ticket: &str,
) -> std::result::Result<String, FileApiError> {
    let full_url = resolve_preview_url(server_origin, entry_url);
    if !is_preview_nav_allowed(&full_url, server_origin, ticket) {
        return Err(FileApiError::UnsupportedServer);
    }
    Ok(full_url)
}

/// Strictly validates whether an embedded HTML preview WebView may navigate to `url`.
///
/// Allows ONLY URLs whose scheme/host/port match `server_origin` AND whose path starts with
/// `{origin_base_path}/preview/{ticket}/` with a non-empty relative path and no traversal/encoded
/// separator evasions. All other URLs (same-origin `/api/*`, other tickets, `file://`, external
/// `https://`, `javascript:`, etc.) return `false`.
pub fn is_preview_nav_allowed(url: &str, server_origin: &str, ticket: &str) -> bool {
    if ticket.is_empty()
        || !ticket
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return false;
    }
    if url.chars().any(char::is_control) {
        return false;
    }

    let Ok(parsed_origin) = Url::parse(server_origin) else {
        return false;
    };
    if !matches!(parsed_origin.scheme(), "http" | "https") {
        return false;
    }

    let Ok(parsed_url) = Url::parse(url) else {
        return false;
    };
    if parsed_url.origin() != parsed_origin.origin() {
        return false;
    }
    if !parsed_url.username().is_empty() || parsed_url.password().is_some() {
        return false;
    }

    // Reject raw traversal or encoded path separators before `Url` normalization could hide them.
    let raw_before_qf = url.split(['?', '#']).next().unwrap_or(url);
    let raw_lower = raw_before_qf.to_ascii_lowercase();
    if raw_lower.contains("%2f")
        || raw_lower.contains("%5c")
        || raw_lower.contains("%00")
        || raw_before_qf.contains('\\')
    {
        return false;
    }
    if let Some(after_scheme) = raw_before_qf.split_once("://").map(|(_, rest)| rest)
        && let Some(path_start) = after_scheme.find('/')
    {
        let raw_path = &after_scheme[path_start..];
        if raw_path.split('/').any(|seg| seg == "..") {
            return false;
        }
    }

    let base_prefix = parsed_origin.path().trim_end_matches('/');
    let required_prefix = format!("{base_prefix}/preview/{ticket}/");
    match parsed_url.path().strip_prefix(&required_prefix) {
        Some(rest) => !rest.is_empty(),
        None => false,
    }
}

/// Decision for handling a navigation or new-window request originating inside an embedded
/// HTML preview WebView.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewNavDecision {
    /// Scoped same-origin preview resource (`{server_origin}/preview/{ticket}/...`): allow in WebView.
    AllowInWebView,
    /// Safe cross-origin `http(s)://` (without embedded credentials) or `mailto:` URL: open in system browser.
    OpenExternal,
    /// Same-origin non-preview URLs (e.g. `/api/*`, `/`, other tickets, traversals), credentialed URLs,
    /// or disallowed schemes (`file://`, `javascript:`, `data:`): block completely without launching browser.
    Reject,
}

/// Classifies how the embedded HTML preview WebView should handle a requested URL.
pub fn classify_preview_navigation(
    url: &str,
    server_origin: &str,
    ticket: &str,
) -> PreviewNavDecision {
    if is_preview_nav_allowed(url, server_origin, ticket) {
        return PreviewNavDecision::AllowInWebView;
    }
    if !is_safe_external_open_url(url) {
        return PreviewNavDecision::Reject;
    }
    let Ok(parsed_url) = Url::parse(url.trim()) else {
        return PreviewNavDecision::Reject;
    };
    if !parsed_url.username().is_empty() || parsed_url.password().is_some() {
        return PreviewNavDecision::Reject;
    }
    match parsed_url.scheme() {
        "mailto" => PreviewNavDecision::OpenExternal,
        "http" | "https" => {
            let Ok(parsed_origin) = Url::parse(server_origin) else {
                return PreviewNavDecision::Reject;
            };
            if parsed_url.origin() == parsed_origin.origin() {
                return PreviewNavDecision::Reject;
            }
            PreviewNavDecision::OpenExternal
        }
        _ => PreviewNavDecision::Reject,
    }
}

/// Fetches file metadata and then loads the appropriate content or mints a fresh HTML preview ticket.
pub async fn load_file_viewer_payload(
    http: &GateHttpClient,
    req: &FileViewerRequest,
) -> std::result::Result<LoadedFilePayload, FileApiError> {
    let meta = http
        .fetch_file_meta(
            &req.raw_path,
            req.base_cwd.as_deref(),
            req.base_file.as_deref(),
        )
        .await?;

    if !meta.previewable || meta.kind == FileKind::Binary {
        return Ok(LoadedFilePayload::Unsupported { meta });
    }

    match meta.kind {
        FileKind::Html => {
            // Always mint a fresh ticket (including on Refresh) so expired URLs are never reused.
            let preview = http
                .create_file_preview(
                    &meta.path,
                    req.base_cwd.as_deref(),
                    req.base_file.as_deref(),
                )
                .await?;
            let server_origin = http.base_url().to_string();
            let full_url =
                resolve_validated_preview_url(&server_origin, &preview.entry_url, &preview.ticket)?;
            Ok(LoadedFilePayload::Html {
                meta,
                preview,
                full_url,
                server_origin,
            })
        }
        FileKind::Image => {
            let content = http.fetch_file_content(&meta.path, None, None).await?;
            Ok(LoadedFilePayload::Image {
                meta,
                bytes: content.bytes,
                content_type: content.content_type,
            })
        }
        FileKind::Markdown => {
            let content = http.fetch_file_content(&meta.path, None, None).await?;
            let source = String::from_utf8_lossy(&content.bytes).into_owned();
            Ok(LoadedFilePayload::Markdown { meta, source })
        }
        FileKind::Text => {
            let content = http.fetch_file_content(&meta.path, None, None).await?;
            let text = String::from_utf8_lossy(&content.bytes).into_owned();
            Ok(LoadedFilePayload::Text { meta, text })
        }
        FileKind::Binary => Ok(LoadedFilePayload::Unsupported { meta }),
    }
}

pub fn split_text_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
        .collect();
    if lines.len() > 1 && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

/// Returns the index of the widest line so GPUI's `uniform_list` measures horizontal
/// content width against the widest line rather than defaulting to line 0.
pub fn widest_line_index(lines: &[String]) -> Option<usize> {
    lines
        .iter()
        .enumerate()
        .max_by_key(|(_, line)| {
            line.chars()
                .map(|ch| {
                    if ch == '\t' {
                        4
                    } else if !ch.is_ascii() {
                        2
                    } else {
                        1
                    }
                })
                .sum::<usize>()
        })
        .map(|(idx, _)| idx)
}

fn basename_of_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .to_string()
}

fn format_line_badge(line_start: Option<u32>, line_end: Option<u32>) -> Option<String> {
    let start = line_start.filter(|&n| n >= 1)?;
    if let Some(end) = line_end.filter(|&e| e > start) {
        Some(format!("L{start}-L{end}"))
    } else {
        Some(format!("L{start}"))
    }
}

#[inline(never)]
pub fn render_file_viewer_modal(
    workbench: &GatetermWorkbench,
    window: &mut Window,
    cx: &mut Context<GatetermWorkbench>,
) -> Option<AnyElement> {
    let state = &workbench.file_viewer_modal;
    if !state.open {
        return None;
    }

    let locale = workbench.locale;
    let vp = window.viewport_size();
    let modal_w = (vp.width.as_f32() * 0.88).clamp(480.0, 1560.0);
    let modal_h = (vp.height.as_f32() * 0.88).clamp(360.0, 1120.0);
    let content_est_w = (modal_w - 48.0).max(200.0);
    let content_est_h = (modal_h - 116.0).max(160.0);

    let can_go_back = state.can_go_back();
    let display_name: SharedString = state.display_name(locale).into();
    let display_path = state.display_path();
    let kind_badge = state
        .meta
        .as_ref()
        .map(|m| locale.file_kind_label(m.kind))
        .or_else(|| {
            state
                .current_entry()
                .and_then(|e| e.kind)
                .map(|k| locale.file_kind_label(k))
        });
    let line_badge = state
        .current_entry()
        .and_then(|e| format_line_badge(e.request.line_start, e.request.line_end));
    let path_copied = state.path_copied;
    let copy_path_val = display_path.clone();

    let header = h_flex()
        .w_full()
        .min_h(px(48.0))
        .px_3()
        .py_1p5()
        .gap_2()
        .items_center()
        .justify_between()
        .bg(cx.theme().tab_bar)
        .border_b_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .flex_1()
                .min_w(px(0.0))
                .items_center()
                .gap_2()
                .children(can_go_back.then(|| {
                    Button::new("fv-back")
                        .xsmall()
                        .secondary()
                        .icon(IconName::ArrowLeft)
                        .label(locale.t("返回", "Back"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.file_viewer_go_back(window, cx);
                        }))
                }))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap_0p5()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .min_w(px(0.0))
                                .child(
                                    div()
                                        .truncate()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(cx.theme().foreground)
                                        .child(display_name),
                                )
                                .children(kind_badge.map(|label| {
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(cx.theme().secondary)
                                        .border_1()
                                        .border_color(cx.theme().border)
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cx.theme().muted_foreground)
                                        .child(label)
                                }))
                                .children(line_badge.map(|badge| {
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(cx.theme().primary.opacity(0.16))
                                        .border_1()
                                        .border_color(cx.theme().primary.opacity(0.4))
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cx.theme().primary)
                                        .child(SharedString::from(badge))
                                })),
                        )
                        .children((!display_path.is_empty()).then(|| {
                            let label: SharedString = if path_copied {
                                format!(
                                    "{} · {display_path}",
                                    locale.t("已复制路径", "Path copied")
                                )
                                .into()
                            } else {
                                display_path.clone().into()
                            };
                            h_flex()
                                .id("fv-copy-path-btn")
                                .min_w(px(0.0))
                                .items_center()
                                .gap_1()
                                .cursor_pointer()
                                .text_xs()
                                .text_color(if path_copied {
                                    cx.theme().success
                                } else {
                                    cx.theme().muted_foreground
                                })
                                .hover(|s| s.text_color(cx.theme().foreground))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_path_val.clone(),
                                    ));
                                    this.mark_file_viewer_path_copied(cx);
                                }))
                                .child(
                                    Icon::new(if path_copied {
                                        IconName::Check
                                    } else {
                                        IconName::Copy
                                    })
                                    .xsmall(),
                                )
                                .child(div().flex_1().min_w(px(0.0)).truncate().child(label))
                        })),
                ),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .child(
                    Button::new("fv-refresh")
                        .xsmall()
                        .ghost()
                        .icon(IconName::RefreshCw)
                        .tooltip(locale.t("刷新", "Refresh"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.refresh_file_viewer(window, cx);
                        })),
                )
                .child(
                    Button::new("fv-close")
                        .xsmall()
                        .ghost()
                        .icon(IconName::Close)
                        .tooltip(locale.t("关闭 (Esc)", "Close (Esc)"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_file_viewer(window, cx);
                        })),
                ),
        );

    let body: AnyElement = match &state.body {
        FileViewerBody::Loading => v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2p5()
            .child(Spinner::new().small().color(cx.theme().primary))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(locale.t("正在加载远程文件…", "Loading remote file...")),
            )
            .into_any_element(),

        FileViewerBody::Image {
            render_image,
            natural_width,
            natural_height,
            zoom,
        } => {
            let nat_w = *natural_width;
            let nat_h = *natural_height;
            let cur_zoom = *zoom;
            let size_text = state
                .meta
                .as_ref()
                .map(|m| format!(" · {}", format_bytes(m.size)))
                .unwrap_or_default();
            let zoom_label: SharedString = match cur_zoom {
                ImageZoomMode::Fit => locale.t("适应", "Fit").into(),
                ImageZoomMode::Scale(s) => format!("{}%", (s * 100.0).round() as i32).into(),
            };
            let dim_label: SharedString =
                format!("{} × {}{size_text}", nat_w.round() as u32, nat_h.round() as u32).into();

            let toolbar = h_flex()
                .w_full()
                .px_3()
                .py_1p5()
                .items_center()
                .justify_between()
                .bg(cx.theme().secondary.opacity(0.45))
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(dim_label),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Button::new("fv-img-zoom-out")
                                .xsmall()
                                .ghost()
                                .icon(IconName::Minus)
                                .tooltip(locale.t("缩小", "Zoom Out"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.file_viewer_modal.step_image_zoom(
                                        content_est_w,
                                        content_est_h,
                                        false,
                                    );
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .min_w(px(44.0))
                                .text_center()
                                .text_xs()
                                .text_color(cx.theme().foreground)
                                .child(zoom_label),
                        )
                        .child(
                            Button::new("fv-img-zoom-in")
                                .xsmall()
                                .ghost()
                                .icon(IconName::Plus)
                                .tooltip(locale.t("放大", "Zoom In"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.file_viewer_modal.step_image_zoom(
                                        content_est_w,
                                        content_est_h,
                                        true,
                                    );
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("fv-img-fit")
                                .xsmall()
                                .with_variant(if matches!(cur_zoom, ImageZoomMode::Fit) {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Ghost
                                })
                                .label(locale.t("适应窗口", "Fit"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.file_viewer_modal.set_image_zoom(ImageZoomMode::Fit);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("fv-img-1to1")
                                .xsmall()
                                .with_variant(
                                    if matches!(cur_zoom, ImageZoomMode::Scale(s) if (s - 1.0).abs() < 0.01)
                                    {
                                        ButtonVariant::Primary
                                    } else {
                                        ButtonVariant::Ghost
                                    },
                                )
                                .label("1:1")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.file_viewer_modal
                                        .set_image_zoom(ImageZoomMode::Scale(1.0));
                                    cx.notify();
                                })),
                        ),
                );

            let stage: AnyElement = match cur_zoom {
                ImageZoomMode::Fit => div()
                    .flex_1()
                    .size_full()
                    .p_4()
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .child(
                        img(ImageSource::Render(render_image.clone()))
                            .w_full()
                            .h_full()
                            .max_w(px(nat_w))
                            .max_h(px(nat_h))
                            .object_fit(ObjectFit::Contain),
                    )
                    .into_any_element(),
                ImageZoomMode::Scale(scale) => {
                    let scaled_w = (nat_w * scale).max(1.0);
                    let scaled_h = (nat_h * scale).max(1.0);
                    div()
                        .id("fv-img-scroll")
                        .flex_1()
                        .size_full()
                        .overflow_scrollbar()
                        .child(
                            div()
                                .min_w_full()
                                .min_h_full()
                                .p_4()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    img(ImageSource::Render(render_image.clone()))
                                        .w(px(scaled_w))
                                        .h(px(scaled_h))
                                        .flex_shrink_0()
                                        .object_fit(ObjectFit::Contain),
                                ),
                        )
                        .into_any_element()
                }
            };

            v_flex()
                .size_full()
                .overflow_hidden()
                .child(toolbar)
                .child(stage)
                .into_any_element()
        }

        FileViewerBody::Markdown {
            doc,
            canonical_path,
        } => {
            let server_id = state
                .current_entry()
                .map(|e| e.request.server_id.clone())
                .unwrap_or_else(|| workbench.active_server_id.clone());
            let base_cwd = state
                .current_entry()
                .and_then(|e| e.request.base_cwd.clone());
            let weak_open = cx.weak_entity();
            let on_open_file: OpenFileCallback = Rc::new(move |req, window, cx| {
                if let Some(wb) = weak_open.upgrade() {
                    wb.update(cx, |this, cx| {
                        this.open_file_viewer(req, window, cx);
                    });
                }
            });
            let weak_img = cx.weak_entity();
            let on_request_image: RequestInlineImageCallback = Rc::new(move |key, cx| {
                let weak = weak_img.clone();
                cx.defer(move |cx| {
                    if let Some(wb) = weak.upgrade() {
                        wb.update(cx, |this, cx| {
                            this.fetch_inline_markdown_image(key, cx);
                        });
                    }
                });
            });
            let md_ctx = MarkdownRenderContext {
                id_prefix: format!("fv-md-{}", state.load_generation),
                server_id,
                base_cwd,
                base_file: Some(canonical_path.clone()),
                locale,
                mono_font: SharedString::from(workbench.config.font_family.clone()),
                image_cache: &workbench.inline_image_cache,
                on_open_file,
                on_request_image,
            };
            let rendered_doc = render_markdown_document(doc, &md_ctx, cx);
            div()
                .id("fv-md-scroll")
                .size_full()
                .overflow_y_scrollbar()
                .p_5()
                .child(
                    div()
                        .w_full()
                        .max_w(px(960.0))
                        .mx_auto()
                        .child(rendered_doc),
                )
                .into_any_element()
        }

        FileViewerBody::Text {
            lines,
            widest_line_idx,
            line_start,
            line_end,
            is_html_source,
        } => {
            let lines_arc = lines.clone();
            let line_count = lines_arc.len();
            let hl_start = (*line_start).filter(|&n| n >= 1);
            let hl_end = hl_start.map(|s| line_end.unwrap_or(s).max(s));
            let gutter_digits = line_count.max(1).to_string().len().max(3);
            let gutter_w = px((gutter_digits as f32) * 8.5 + 18.0);
            let mono_font = SharedString::from(workbench.config.font_family.clone());
            let fg = cx.theme().foreground;
            let muted_fg = cx.theme().muted_foreground;
            let primary = cx.theme().primary;
            let border = cx.theme().border;
            let hl_bg = primary.opacity(0.16);
            let scroll_handle = state.text_scroll_handle.clone();

            let list = uniform_list("fv-code-lines", line_count, move |range, _window, _cx| {
                range
                    .map(|idx| {
                        let line_no = (idx + 1) as u32;
                        let is_hl = hl_start
                            .zip(hl_end)
                            .is_some_and(|(s, e)| line_no >= s && line_no <= e);
                        let line_str: SharedString = lines_arc
                            .get(idx)
                            .cloned()
                            .unwrap_or_default()
                            .into();
                        let num_str: SharedString = line_no.to_string().into();

                        let mut row = h_flex()
                            .min_w_full()
                            .h(px(21.0))
                            .items_center()
                            .font_family(mono_font.clone())
                            .text_xs();
                        if is_hl {
                            row = row.bg(hl_bg).border_l_2().border_color(primary);
                        } else {
                            row = row.border_l_2().border_color(gpui::transparent_black());
                        }
                        row.child(
                            div()
                                .w(gutter_w)
                                .flex_shrink_0()
                                .pr_2p5()
                                .pl_1p5()
                                .text_right()
                                .text_color(if is_hl { primary } else { muted_fg })
                                .border_r_1()
                                .border_color(border.opacity(0.45))
                                .child(num_str),
                        )
                        .child(
                            div()
                                .pl_3()
                                .pr_4()
                                .whitespace_nowrap()
                                .text_color(fg)
                                .child(line_str),
                        )
                    })
                    .collect()
            })
            .size_full()
            .with_width_from_item(*widest_line_idx)
            .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
            .track_scroll(&scroll_handle);

            let list_container = div()
                .flex_1()
                .size_full()
                .relative()
                .overflow_hidden()
                .child(list)
                .scrollbar(&scroll_handle, ScrollbarAxis::Both);

            if *is_html_source {
                v_flex()
                    .size_full()
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .w_full()
                            .px_3()
                            .py_1p5()
                            .items_center()
                            .justify_between()
                            .bg(cx.theme().secondary.opacity(0.45))
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(locale.t("HTML 源码视图（只读）", "HTML Source View (Read-only)")),
                            )
                            .child(
                                Button::new("fv-html-source-back-preview")
                                    .xsmall()
                                    .secondary()
                                    .icon(IconName::RefreshCw)
                                    .label(locale.t("返回 HTML 预览", "Back to HTML Preview"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.refresh_file_viewer(window, cx);
                                    })),
                            ),
                    )
                    .child(list_container)
                    .into_any_element()
            } else {
                list_container.into_any_element()
            }
        }

        FileViewerBody::Html {
            ticket,
            full_url,
            server_origin,
            webview_error,
            ..
        } => {
            #[cfg(any(
                windows,
                target_os = "macos",
                all(target_os = "linux", feature = "linux-webview")
            ))]
            if let FileViewerBody::Html {
                webview: Some(wv), ..
            } = &state.body
            {
                return Some(render_modal_shell(
                    state,
                    modal_w,
                    modal_h,
                    header,
                    div().size_full().overflow_hidden().child(wv.clone()).into_any_element(),
                    cx,
                ));
            }

            let open_url = full_url.clone();
            let open_origin = server_origin.clone();
            let open_ticket = ticket.clone();
            let reason_text = if let Some(err) = webview_error {
                match locale {
                    Locale::ZhCn => format!("内嵌 WebView 初始化失败（{err}），已回退到安全预览选项。"),
                    Locale::En => format!("Embedded WebView could not be initialized ({err})."),
                }
            } else if !crate::system::webview::EMBEDDED_WEBVIEW_COMPILED {
                locale
                    .t(
                        "当前 Linux 构建未编入 WebKitGTK 依赖，保持零动态库与原生 Wayland 体验。你可以经由临时受限预览链接在系统浏览器中打开，或直接查看 HTML 源码。",
                        "This Linux build omits WebKitGTK to stay dependency-free and Wayland-native. Open this scoped preview URL in your system browser or inspect the HTML source below.",
                    )
                    .to_string()
            } else {
                locale
                    .t(
                        "当前会话环境不支持内嵌 WebView（如纯 Wayland 会话）。你可以在系统浏览器中打开受限预览链接，或直接查看 HTML 源码。",
                        "Embedded WebView is unavailable in this display session (e.g. native Wayland). Open this scoped preview URL in your system browser or view the HTML source.",
                    )
                    .to_string()
            };

            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_6()
                .child(
                    v_flex()
                        .max_w(px(520.0))
                        .p_5()
                        .gap_3()
                        .rounded(px(8.0))
                        .bg(cx.theme().secondary.opacity(0.45))
                        .border_1()
                        .border_color(cx.theme().border)
                        .items_center()
                        .child(
                            Icon::new(IconName::Globe)
                                .large()
                                .text_color(cx.theme().primary),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().foreground)
                                .child(locale.t("HTML 预览", "HTML Preview")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_center()
                                .text_color(cx.theme().muted_foreground)
                                .child(SharedString::from(reason_text)),
                        )
                        .child(
                            h_flex()
                                .pt_1()
                                .items_center()
                                .gap_2()
                                .flex_wrap()
                                .justify_center()
                                .child(
                                    Button::new("fv-html-open-browser")
                                        .small()
                                        .primary()
                                        .icon(IconName::ExternalLink)
                                        .label(locale.t("在系统浏览器中打开", "Open in System Browser"))
                                        .on_click(move |_, _, _| {
                                            if is_preview_nav_allowed(
                                                &open_url,
                                                &open_origin,
                                                &open_ticket,
                                            ) {
                                                let _ = open::that_detached(&open_url);
                                            }
                                        }),
                                )
                                .child(
                                    Button::new("fv-html-view-source")
                                        .small()
                                        .secondary()
                                        .icon(IconName::FileText)
                                        .label(locale.t("查看 HTML 源码", "View HTML Source"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.view_file_viewer_html_source(cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element()
        }

        FileViewerBody::Unsupported {
            message,
            meta_summary,
            path_display,
        } => v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .p_6()
            .gap_2p5()
            .child(
                Icon::new(IconName::Info)
                    .large()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().foreground)
                    .child(SharedString::from(message.clone())),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(meta_summary.clone())),
            )
            .children((!path_display.is_empty()).then(|| {
                div()
                    .max_w(px(640.0))
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(path_display.clone()))
            }))
            .into_any_element(),

        FileViewerBody::Error {
            error,
            path_display,
        } => {
            let msg = locale.file_api_error_message(error);
            let show_retry = error.is_retryable();
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_6()
                .gap_2p5()
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .large()
                        .text_color(cx.theme().danger),
                )
                .child(
                    div()
                        .max_w(px(560.0))
                        .text_center()
                        .text_sm()
                        .text_color(cx.theme().foreground)
                        .child(SharedString::from(msg)),
                )
                .children((!path_display.is_empty()).then(|| {
                    div()
                        .max_w(px(640.0))
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(path_display.clone()))
                }))
                .children(show_retry.then(|| {
                    Button::new("fv-error-retry")
                        .small()
                        .secondary()
                        .icon(IconName::RefreshCw)
                        .label(locale.t("重试", "Retry"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.refresh_file_viewer(window, cx);
                        }))
                }))
                .into_any_element()
        }
    };

    Some(render_modal_shell(state, modal_w, modal_h, header, body, cx))
}

fn render_modal_shell(
    state: &FileViewerModalState,
    modal_w: f32,
    modal_h: f32,
    header: impl IntoElement,
    body: AnyElement,
    cx: &mut Context<GatetermWorkbench>,
) -> AnyElement {
    let card = v_flex()
        .id("file-viewer-modal-card")
        .occlude()
        .w(px(modal_w))
        .h(px(modal_h))
        .rounded(px(8.0))
        .bg(cx.theme().background)
        .border_1()
        .border_color(cx.theme().border)
        .shadow_lg()
        .overflow_hidden()
        .capture_any_mouse_down(cx.listener(|this, _, _, _| {
            this.file_viewer_modal.on_card_mouse_down();
        }))
        .capture_any_mouse_up(cx.listener(|this, _, _, _| {
            this.file_viewer_modal.on_card_mouse_up();
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.file_viewer_modal.on_card_mouse_down();
                cx.stop_propagation();
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.file_viewer_modal.on_card_mouse_up();
                cx.stop_propagation();
            }),
        )
        .child(header)
        .child(
            div()
                .flex_1()
                .size_full()
                .min_h(px(0.0))
                .overflow_hidden()
                .child(body),
        );

    let mut backdrop = div()
        .id("file-viewer-modal-backdrop")
        .occlude()
        .absolute()
        .inset_0()
        .bg(gpui::black().opacity(0.6))
        .flex()
        .items_center()
        .justify_center()
        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
            let key = ev.keystroke.key.to_ascii_lowercase();
            let m = &ev.keystroke.modifiers;
            if key == "escape" && !m.control && !m.alt && !m.platform && !m.shift {
                this.close_file_viewer(window, cx);
                window.prevent_default();
                cx.stop_propagation();
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.file_viewer_modal.on_backdrop_mouse_down();
                cx.stop_propagation();
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                if this.file_viewer_modal.on_backdrop_mouse_up() {
                    this.close_file_viewer(window, cx);
                }
            }),
        )
        .child(card);

    if let Some(fh) = &state.focus_handle {
        backdrop = backdrop.track_focus(fh);
    }

    backdrop.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::api::{FileApiError, FileKind, GateHttpClient};
    use crate::ui::markdown::{MarkdownLinkAction, resolve_markdown_link_action};
    use gateterm_client_core::markdown::{MdBlock, MdLinkKind, parse_markdown};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn file_viewer_history_stack_push_nested_relative_back_and_clear() {
        let mut state = FileViewerModalState::default();
        assert!(!state.open);
        assert!(!state.can_go_back());

        // 1. Open initial Markdown document from ChatView with base_cwd and line anchor
        let (gen1, req1) = state.open_request(FileViewerRequest {
            server_id: "srv-1".into(),
            raw_path: "docs/index.md".into(),
            base_cwd: Some("/repo".into()),
            base_file: None,
            line_start: Some(5),
            line_end: None,
        });
        assert!(state.open);
        assert!(!state.can_go_back());
        assert_eq!(req1.raw_path, "docs/index.md");
        assert_eq!(req1.base_cwd.as_deref(), Some("/repo"));
        assert_eq!(req1.base_file, None);
        assert_eq!(req1.line_start, Some(5));

        state.record_loaded_meta(
            gen1,
            "/repo/docs/index.md".into(),
            "index.md".into(),
            FileKind::Markdown,
        );

        // 2. Navigate to nested relative link inside the open Markdown doc:
        //    inherits active canonical_path as base_file and preserves base_cwd.
        let (gen2, req2) = state.open_request(FileViewerRequest {
            server_id: "srv-1".into(),
            raw_path: "guide/setup.md".into(),
            base_cwd: None,
            base_file: None,
            line_start: Some(12),
            line_end: Some(20),
        });
        assert!(gen2 > gen1);
        assert!(state.can_go_back());
        assert_eq!(req2.base_file.as_deref(), Some("/repo/docs/index.md"));
        assert_eq!(req2.base_cwd.as_deref(), Some("/repo"));
        assert_eq!(req2.line_start, Some(12));
        assert_eq!(req2.line_end, Some(20));

        state.record_loaded_meta(
            gen2,
            "/repo/docs/guide/setup.md".into(),
            "setup.md".into(),
            FileKind::Markdown,
        );

        // 3. Third hop inherits second doc's canonical path as base_file
        let (gen3, req3) = state.open_request(FileViewerRequest {
            server_id: "srv-1".into(),
            raw_path: "./diagram.png".into(),
            base_cwd: None,
            base_file: None,
            line_start: None,
            line_end: None,
        });
        assert!(gen3 > gen2);
        assert_eq!(req3.base_file.as_deref(), Some("/repo/docs/guide/setup.md"));
        assert_eq!(state.history_len(), 3);

        // 4. Back restores second entry's base_file and line_start..=line_end
        let (gen_back1, back1) = state.go_back().expect("should pop to second doc");
        assert!(gen_back1 > gen3);
        assert_eq!(back1.raw_path, "guide/setup.md");
        assert_eq!(back1.base_file.as_deref(), Some("/repo/docs/index.md"));
        assert_eq!(back1.line_start, Some(12));
        assert_eq!(back1.line_end, Some(20));
        assert!(state.can_go_back());

        // 5. Back again restores root doc and original line_start
        let (gen_back2, back2) = state.go_back().expect("should pop to root doc");
        assert!(gen_back2 > gen_back1);
        assert_eq!(back2.raw_path, "docs/index.md");
        assert_eq!(back2.base_file, None);
        assert_eq!(back2.line_start, Some(5));
        assert_eq!(back2.line_end, None);
        assert!(!state.can_go_back());
        assert!(state.go_back().is_none());

        // 6. Close clears history stack and invalidates generation
        state.close();
        assert!(!state.open);
        assert_eq!(state.history_len(), 0);
        assert!(!state.can_go_back());
    }

    #[test]
    fn file_viewer_is_preview_nav_allowed_enforces_origin_and_ticket_prefix() {
        let origin = "http://127.0.0.1:7683";
        let ticket = "0123456789abcdef0123456789abcdef";

        // Allowed: same origin + /preview/{ticket}/...
        assert!(is_preview_nav_allowed(
            "http://127.0.0.1:7683/preview/0123456789abcdef0123456789abcdef/report.html",
            origin,
            ticket,
        ));
        assert!(is_preview_nav_allowed(
            "http://127.0.0.1:7683/preview/0123456789abcdef0123456789abcdef/sub/page.html?v=1#sec",
            origin,
            ticket,
        ));

        // Allowed: reverse proxy with base path prefix
        assert!(is_preview_nav_allowed(
            "https://term.example.com/gateterm/preview/0123456789abcdef0123456789abcdef/index.html",
            "https://term.example.com/gateterm",
            ticket,
        ));

        // Rejected: same origin API / root / other ticket / traversal / bare prefix
        for blocked in [
            "http://127.0.0.1:7683/api/sessions",
            "http://127.0.0.1:7683/",
            "http://127.0.0.1:7683/preview/other-ticket/report.html",
            "http://127.0.0.1:7683/preview/0123456789abcdef0123456789abcdef",
            "http://127.0.0.1:7683/preview/0123456789abcdef0123456789abcdef/",
            "http://127.0.0.1:7683/preview/0123456789abcdef0123456789abcdef/../../api/sessions",
            "http://127.0.0.1:7683/preview/0123456789abcdef0123456789abcdef/..%2F..%2Fapi/sessions",
            "http://127.0.0.1:7683/preview/0123456789abcdef0123456789abcdef/a%5Cb.html",
            "file:///etc/passwd",
            "file:///C:/Windows/win.ini",
            "https://example.com/docs",
            "https://127.0.0.1:7683/preview/0123456789abcdef0123456789abcdef/report.html",
            "http://127.0.0.1:9999/preview/0123456789abcdef0123456789abcdef/report.html",
            "javascript:alert(1)",
            "data:text/html,<h1>hi</h1>",
            "mailto:user@example.com",
            "http://user:pass@127.0.0.1:7683/preview/0123456789abcdef0123456789abcdef/report.html",
        ] {
            assert!(
                !is_preview_nav_allowed(blocked, origin, ticket),
                "expected URL to be rejected: {blocked}"
            );
        }

        // Prefix mismatch on reverse proxy
        assert!(!is_preview_nav_allowed(
            "https://term.example.com/preview/0123456789abcdef0123456789abcdef/index.html",
            "https://term.example.com/gateterm",
            ticket,
        ));
        // Empty or invalid ticket rejected
        assert!(!is_preview_nav_allowed(
            "http://127.0.0.1:7683/preview//report.html",
            origin,
            "",
        ));
        assert!(!is_preview_nav_allowed(
            "http://127.0.0.1:7683/preview/../api/report.html",
            origin,
            "../api",
        ));
    }

    #[test]
    fn file_viewer_classify_preview_navigation_blocks_same_origin_and_credentials_from_external_browser() {
        let origin = "http://127.0.0.1:7683";
        let ticket = "0123456789abcdef0123456789abcdef";

        // Scoped preview resources stay inside WebView
        assert_eq!(
            classify_preview_navigation(
                "http://127.0.0.1:7683/preview/0123456789abcdef0123456789abcdef/sub/page.html",
                origin,
                ticket,
            ),
            PreviewNavDecision::AllowInWebView
        );

        // Same-origin non-preview paths MUST be rejected (never opened in system browser)
        for same_origin_blocked in [
            "http://127.0.0.1:7683/api/sessions",
            "http://127.0.0.1:7683/",
            "http://127.0.0.1:7683/preview/other-ticket/report.html",
            "http://127.0.0.1:7683/preview/0123456789abcdef0123456789abcdef/",
            "http://127.0.0.1:7683/preview/0123456789abcdef0123456789abcdef/../../api/sessions",
            "http://127.0.0.1:7683/preview/0123456789abcdef0123456789abcdef/..%2F..%2Fapi/sessions",
        ] {
            assert_eq!(
                classify_preview_navigation(same_origin_blocked, origin, ticket),
                PreviewNavDecision::Reject,
                "same-origin URL must be rejected, not opened externally: {same_origin_blocked}"
            );
        }

        // Credentialed URLs (same-origin or cross-origin) and disallowed schemes MUST be rejected
        for unsafe_url in [
            "http://user:pass@127.0.0.1:7683/preview/0123456789abcdef0123456789abcdef/report.html",
            "https://user:pass@example.com/secret",
            "https://user@example.com/path",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<h1>hi</h1>",
            "中文:test",
        ] {
            assert_eq!(
                classify_preview_navigation(unsafe_url, origin, ticket),
                PreviewNavDecision::Reject,
                "unsafe/credentialed URL must be rejected: {unsafe_url}"
            );
        }

        // Safe cross-origin http(s):// and mailto: open externally
        assert_eq!(
            classify_preview_navigation("https://example.com/docs?q=1", origin, ticket),
            PreviewNavDecision::OpenExternal
        );
        assert_eq!(
            classify_preview_navigation("http://example.org/page", origin, ticket),
            PreviewNavDecision::OpenExternal
        );
        assert_eq!(
            classify_preview_navigation("mailto:dev@example.com", origin, ticket),
            PreviewNavDecision::OpenExternal
        );
    }

    #[test]
    fn file_viewer_resolve_validated_preview_url_rejects_out_of_scope_entry_urls() {
        let origin = "http://127.0.0.1:7683";
        let ticket = "0123456789abcdef0123456789abcdef";

        assert_eq!(
            resolve_validated_preview_url(
                origin,
                &format!("/preview/{ticket}/docs/report.html"),
                ticket,
            ),
            Ok(format!("{origin}/preview/{ticket}/docs/report.html"))
        );
        assert_eq!(
            resolve_validated_preview_url(
                "https://term.example.com/gateterm",
                &format!("/preview/{ticket}/report.html"),
                ticket,
            ),
            Ok(format!(
                "https://term.example.com/gateterm/preview/{ticket}/report.html"
            ))
        );

        for bad_entry in [
            "/api/sessions",
            "/preview/other-ticket/report.html",
            &format!("/preview/{ticket}/"),
            &format!("/preview/{ticket}/../../api/sessions"),
            &format!("/preview/{ticket}/..%2F..%2Fapi/sessions"),
            "https://evil.example/phish.html",
            "//evil.example/phish.html",
            "javascript:alert(1)",
            "",
        ] {
            assert_eq!(
                resolve_validated_preview_url(origin, bad_entry, ticket),
                Err(FileApiError::UnsupportedServer),
                "out-of-scope entry_url must be rejected: {bad_entry:?}"
            );
        }
    }

    #[tokio::test]
    async fn file_viewer_load_payload_rejects_out_of_scope_preview_entry_url() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let (status, body) = if first_line.starts_with("GET /api/files/meta") {
                    (
                        "200 OK",
                        r#"{"path":"/srv/docs/report.html","name":"report.html","kind":"html","mime":"text/html; charset=utf-8","size":128,"modified_at":1765160000,"previewable":true,"reason":null}"#,
                    )
                } else {
                    (
                        "200 OK",
                        r#"{"ticket":"ticket0001","entry_url":"/api/sessions","path":"/srv/docs/report.html","name":"report.html","kind":"html","expires_in_secs":600}"#,
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });

        let http = GateHttpClient::new(format!("http://{addr}"), "secret-tok");
        let req = FileViewerRequest {
            server_id: "srv-1".into(),
            raw_path: "docs/report.html".into(),
            base_cwd: Some("/srv".into()),
            base_file: None,
            line_start: None,
            line_end: None,
        };
        let err = load_file_viewer_payload(&http, &req)
            .await
            .expect_err("out-of-scope entry_url must fail with UnsupportedServer");
        assert_eq!(err, FileApiError::UnsupportedServer);
        server.await.unwrap();
    }

    #[test]
    fn file_viewer_widest_line_index_picks_widest_line_even_when_line_one_is_short() {
        assert_eq!(widest_line_index(&[]), None);
        assert_eq!(widest_line_index(&["only".into()]), Some(0));

        let lines: Vec<String> = vec![
            "use std::io;".into(),
            "fn main() {".into(),
            "    println!(\"a very long line that extends far beyond the first line in this source file\");".into(),
            "}".into(),
        ];
        assert_eq!(widest_line_index(&lines), Some(2));

        // Tabs (width 4) and wide non-ASCII chars (width 2) are accounted for
        let mixed: Vec<String> = vec![
            "1234567890".into(),          // width 10
            "\t\t\tabc".into(),           // width 15
            "这是一段很长的中文日志内容".into(), // 12 CJK chars -> width 24
        ];
        assert_eq!(widest_line_index(&mixed), Some(2));
    }

    #[tokio::test]
    async fn file_viewer_html_refresh_mints_fresh_preview_ticket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let preview_calls = Arc::new(AtomicUsize::new(0));
        let preview_calls_srv = preview_calls.clone();

        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let (status, body) = if first_line.starts_with("GET /api/files/meta") {
                    (
                        "200 OK",
                        r#"{"path":"/srv/docs/report.html","name":"report.html","kind":"html","mime":"text/html; charset=utf-8","size":256,"modified_at":1765160000,"previewable":true,"reason":null}"#
                            .to_string(),
                    )
                } else if first_line.starts_with("POST /api/files/preview") {
                    let count = preview_calls_srv.fetch_add(1, Ordering::SeqCst) + 1;
                    let ticket = format!("ticket{count:04}");
                    (
                        "200 OK",
                        format!(
                            r#"{{"ticket":"{ticket}","entry_url":"/preview/{ticket}/docs/report.html","path":"/srv/docs/report.html","name":"report.html","kind":"html","expires_in_secs":600}}"#
                        ),
                    )
                } else {
                    ("404 Not Found", r#"{"error":"not_found","message":"nope"}"#.to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });

        let http = GateHttpClient::new(format!("http://{addr}"), "secret-tok");
        let mut state = FileViewerModalState::default();

        // First open -> mints ticket0001
        let (gen1, req1) = state.open_request(FileViewerRequest {
            server_id: "srv-1".into(),
            raw_path: "docs/report.html".into(),
            base_cwd: Some("/srv".into()),
            base_file: None,
            line_start: None,
            line_end: None,
        });
        let payload1 = load_file_viewer_payload(&http, &req1).await.unwrap();
        let LoadedFilePayload::Html {
            preview: p1,
            full_url: url1,
            ..
        } = &payload1
        else {
            panic!("expected Html payload on initial load");
        };
        assert_eq!(p1.ticket, "ticket0001");
        assert!(url1.ends_with("/preview/ticket0001/docs/report.html"));
        state.apply_loaded_html(gen1, payload1);
        assert_eq!(state.active_html_ticket(), Some("ticket0001"));

        // Refresh -> clears old ticket immediately and mints ticket0002 via fresh POST /api/files/preview
        let (gen2, req2) = state.begin_refresh().expect("refresh should return request");
        assert!(gen2 > gen1);
        assert_eq!(
            state.active_html_ticket(),
            None,
            "refresh must drop previous HTML preview state immediately"
        );
        let payload2 = load_file_viewer_payload(&http, &req2).await.unwrap();
        let LoadedFilePayload::Html {
            preview: p2,
            full_url: url2,
            ..
        } = &payload2
        else {
            panic!("expected Html payload on refresh");
        };
        assert_eq!(p2.ticket, "ticket0002");
        assert_ne!(p2.ticket, "ticket0001");
        assert!(url2.ends_with("/preview/ticket0002/docs/report.html"));
        state.apply_loaded_html(gen2, payload2);
        assert_eq!(state.active_html_ticket(), Some("ticket0002"));
        assert_eq!(preview_calls.load(Ordering::SeqCst), 2);

        server.await.unwrap();
    }

    #[test]
    fn file_viewer_backdrop_ignores_shell_originated_drags() {
        let mut state = FileViewerModalState::default();
        // Direct click on backdrop -> dismiss
        state.on_backdrop_mouse_down();
        assert!(state.on_backdrop_mouse_up());

        // Drag started inside modal card, released on backdrop -> ignore
        state.on_card_mouse_down();
        assert!(!state.on_backdrop_mouse_up());

        // Release on backdrop with no prior backdrop press (e.g. drag out of a child button/webview) -> ignore
        assert!(!state.on_backdrop_mouse_up());

        // Drag started on backdrop, released inside card -> clears flag so later release on backdrop ignores
        state.on_backdrop_mouse_down();
        state.on_card_mouse_up();
        assert!(!state.on_backdrop_mouse_up());

        // Subsequent direct click on backdrop -> dismiss
        state.on_backdrop_mouse_down();
        assert!(state.on_backdrop_mouse_up());
    }

    #[test]
    fn file_viewer_ignores_stale_generation_and_steps_image_zoom_from_fit_scale() {
        let mut state = FileViewerModalState::default();
        let (gen1, _) = state.open_request(FileViewerRequest {
            server_id: "srv-1".into(),
            raw_path: "a.txt".into(),
            base_cwd: None,
            base_file: None,
            line_start: None,
            line_end: None,
        });
        let (_gen2, _) = state.open_request(FileViewerRequest {
            server_id: "srv-1".into(),
            raw_path: "b.txt".into(),
            base_cwd: None,
            base_file: None,
            line_start: None,
            line_end: None,
        });
        // Stale error from gen1 must not overwrite active Loading state for gen2
        state.apply_error(
            gen1,
            FileApiError::NotFound {
                message: "old".into(),
            },
        );
        assert!(matches!(state.body, FileViewerBody::Loading));

        // ImageZoomMode::step zooms smoothly relative to fitted scale (e.g. 0.5 fit -> 0.625 on +)
        let zoomed_in = ImageZoomMode::Fit.step(0.5, true);
        assert_eq!(zoomed_in, ImageZoomMode::Scale(0.625));
        let zoomed_out = ImageZoomMode::Fit.step(0.5, false);
        assert_eq!(zoomed_out, ImageZoomMode::Scale(0.4));
    }

    #[test]
    fn file_viewer_chat_markdown_link_routing_and_image_policy() {
        let doc = parse_markdown(
            "See [design](docs/design.md#L10-L20), [site](https://example.com), and ![ext](https://evil.example/a.png).\n\n![local shot](./shot.png)",
        );

        let mut actions = Vec::new();
        let mut image_blocks = Vec::new();
        for &idx in &doc.root {
            match &doc.blocks[idx as usize] {
                MdBlock::Paragraph { runs } => {
                    for run in runs {
                        if let Some(url) = &run.link {
                            if let Some(act) = resolve_markdown_link_action(
                                run.link_kind,
                                url,
                                "srv-1",
                                Some("/repo"),
                                None,
                            ) {
                                actions.push(act);
                            }
                        }
                    }
                }
                MdBlock::Image { alt, src } => {
                    image_blocks.push((alt.clone(), src.clone()));
                }
                _ => {}
            }
        }

        assert_eq!(
            actions,
            vec![
                MarkdownLinkAction::LocalFile(FileViewerRequest {
                    server_id: "srv-1".into(),
                    raw_path: "docs/design.md".into(),
                    base_cwd: Some("/repo".into()),
                    base_file: None,
                    line_start: Some(10),
                    line_end: Some(20),
                }),
                MarkdownLinkAction::External("https://example.com".into()),
                MarkdownLinkAction::External("https://evil.example/a.png".into()),
            ]
        );
        // Only standalone local images become MdBlock::Image; external http(s) images never auto-fetch.
        assert_eq!(
            image_blocks,
            vec![("local shot".to_string(), "./shot.png".to_string())]
        );

        // Windows file URI with colon line anchor
        let win_act = resolve_markdown_link_action(
            MdLinkKind::LocalFile,
            "file:///C:/repo/src/main.rs:42",
            "srv-1",
            Some(r"C:\repo"),
            Some(r"C:\repo\README.md"),
        );
        assert_eq!(
            win_act,
            Some(MarkdownLinkAction::LocalFile(FileViewerRequest {
                server_id: "srv-1".into(),
                raw_path: "file:///C:/repo/src/main.rs".into(),
                base_cwd: Some(r"C:\repo".into()),
                base_file: Some(r"C:\repo\README.md".into()),
                line_start: Some(42),
                line_end: None,
            }))
        );
    }

    #[test]
    fn file_viewer_error_classify_http_distinguishes_legacy_and_structured_errors() {
        assert_eq!(
            FileApiError::classify_http(404, Some("text/plain"), "404 Not Found"),
            FileApiError::UnsupportedServer
        );
        assert_eq!(
            FileApiError::classify_http(404, Some("text/html; charset=utf-8"), "<html>404</html>"),
            FileApiError::UnsupportedServer
        );
        assert_eq!(
            FileApiError::classify_http(
                200,
                Some("text/html; charset=utf-8"),
                "<!doctype html><html><body>Gateterm SPA</body></html>"
            ),
            FileApiError::UnsupportedServer
        );
        assert_eq!(
            FileApiError::classify_http(
                404,
                Some("application/json"),
                r#"{"error":"not_found","message":"file not found"}"#
            ),
            FileApiError::NotFound {
                message: "file not found".into()
            }
        );
        assert_eq!(
            FileApiError::classify_http(
                403,
                Some("application/json"),
                r#"{"error":"disabled","message":"remote files disabled"}"#
            ),
            FileApiError::Disabled {
                message: "remote files disabled".into()
            }
        );
        assert_eq!(
            FileApiError::classify_http(
                403,
                Some("application/json"),
                r#"{"error":"outside_allowed_roots","message":"outside roots"}"#
            ),
            FileApiError::OutsideAllowedRoots {
                message: "outside roots".into()
            }
        );
        assert_eq!(
            FileApiError::classify_http(
                413,
                Some("application/json"),
                r#"{"error":"too_large","message":"file exceeds limit","limit":2097152}"#
            ),
            FileApiError::TooLarge {
                limit: Some(2_097_152),
                message: "file exceeds limit".into()
            }
        );
        assert_eq!(
            FileApiError::classify_http(
                415,
                Some("application/json"),
                r#"{"error":"binary","message":"binary file"}"#
            ),
            FileApiError::Binary {
                message: "binary file".into()
            }
        );
    }
}
