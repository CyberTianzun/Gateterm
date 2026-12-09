//! Shared GPUI Markdown renderer backed by `gateterm_client_core::markdown`.
//!
//! Used by both `ChatView` (assistant messages) and `file_viewer_modal` (Markdown files).
//!
//! Security & privacy invariants:
//! - External `http(s)://` / `mailto:` runs open via `open::that_detached` after scheme validation.
//! - Local file runs invoke `on_open_file(FileViewerRequest)` with extracted `#L...` / `:line` anchors.
//! - External `http(s)://` Markdown images NEVER auto-fetch; only standalone local `MdBlock::Image`
//!   nodes load authenticated bytes via `GET /api/files/content` with a bounded in-memory LRU cache.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gateterm_client_core::markdown::{
    MdAlign, MdBlock, MdDocument, MdLinkKind, MdRun, classify_link, parse_file_link_target,
};
use gpui::{
    AnyElement, App, ClipboardItem, FontStyle, FontWeight, HighlightStyle, Image, ImageFormat,
    ImageSource, InteractiveElement as _, InteractiveText, IntoElement, ObjectFit,
    ParentElement as _, RenderImage, SharedString, StatefulInteractiveElement as _,
    StrikethroughStyle, Styled as _, StyledImage as _, StyledText, SvgRenderer, UnderlineStyle,
    Window, div, img, px,
};
use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    scroll::ScrollableElement as _,
    v_flex,
};

use super::file_viewer_modal::FileViewerRequest;
use crate::i18n::Locale;

pub const MAX_INLINE_IMAGE_HEIGHT_PX: f32 = 360.0;
pub const DEFAULT_INLINE_IMAGE_CACHE_CAPACITY: usize = 48;
const MAX_BLOCK_DEPTH: usize = 16;

/// Validates that a URL is safe to hand to `open::that` / `open::that_detached`.
/// Allows only `https://`, `http://`, and `mailto:` with non-empty body and no control chars.
pub fn is_safe_external_open_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return false;
    }
    for scheme in ["https://", "http://", "mailto:"] {
        if trimmed.len() > scheme.len()
            && trimmed[..scheme.len()].eq_ignore_ascii_case(scheme)
        {
            return true;
        }
    }
    false
}

/// Resolved click action for a styled Markdown link run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownLinkAction {
    External(String),
    LocalFile(FileViewerRequest),
}

/// Resolves a Markdown link run (`link_kind` + `url`) into either an external browser
/// action or a remote [`FileViewerRequest`] with line-anchor extraction.
pub fn resolve_markdown_link_action(
    link_kind: MdLinkKind,
    url: &str,
    server_id: &str,
    base_cwd: Option<&str>,
    base_file: Option<&str>,
) -> Option<MarkdownLinkAction> {
    match link_kind {
        MdLinkKind::None => None,
        MdLinkKind::External => {
            is_safe_external_open_url(url).then(|| MarkdownLinkAction::External(url.trim().to_string()))
        }
        MdLinkKind::LocalFile => {
            let target = parse_file_link_target(url);
            if target.raw_path.is_empty() {
                return None;
            }
            Some(MarkdownLinkAction::LocalFile(FileViewerRequest {
                server_id: server_id.to_string(),
                raw_path: target.raw_path,
                base_cwd: base_cwd.filter(|s| !s.is_empty()).map(str::to_string),
                base_file: base_file.filter(|s| !s.is_empty()).map(str::to_string),
                line_start: target.line_start,
                line_end: target.line_end,
            }))
        }
    }
}

/// Cache key for authenticated inline Markdown image thumbnails.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InlineImageKey {
    pub server_id: String,
    pub src: String,
    pub base_cwd: Option<String>,
    pub base_file: Option<String>,
}

#[derive(Clone)]
pub enum CachedInlineImage {
    Loading,
    Ready {
        image: Arc<RenderImage>,
        natural_width: f32,
        natural_height: f32,
    },
    Failed,
}

#[derive(Clone)]
pub enum InlineImageLookup {
    StartFetch,
    Cached(CachedInlineImage),
}

/// Bounded in-memory LRU cache for Markdown `MdBlock::Image` thumbnails.
pub struct InlineImageCache {
    capacity: usize,
    entries: HashMap<InlineImageKey, CachedInlineImage>,
    order: VecDeque<InlineImageKey>,
}

impl Default for InlineImageCache {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_INLINE_IMAGE_CACHE_CAPACITY)
    }
}

impl InlineImageCache {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn touch(&mut self, key: &InlineImageKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone());
    }

    fn evict_if_needed(&mut self) {
        while self.entries.len() > self.capacity {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }

    /// Looks up `key`. If absent, records `Loading` (evicting LRU entries past capacity)
    /// and returns [`InlineImageLookup::StartFetch`] so callers trigger a single fetch.
    pub fn get_or_begin(&mut self, key: &InlineImageKey) -> InlineImageLookup {
        if let Some(entry) = self.entries.get(key).cloned() {
            self.touch(key);
            return InlineImageLookup::Cached(entry);
        }
        self.entries.insert(key.clone(), CachedInlineImage::Loading);
        self.order.push_back(key.clone());
        self.evict_if_needed();
        InlineImageLookup::StartFetch
    }

    /// Completes an in-flight inline image load with either decoded image data or failure.
    pub fn finish(&mut self, key: &InlineImageKey, decoded: Option<(Arc<RenderImage>, f32, f32)>) {
        let value = match decoded {
            Some((image, natural_width, natural_height)) => CachedInlineImage::Ready {
                image,
                natural_width,
                natural_height,
            },
            None => CachedInlineImage::Failed,
        };
        let existed = self.entries.contains_key(key);
        self.entries.insert(key.clone(), value);
        if existed {
            self.touch(key);
        } else {
            self.order.push_back(key.clone());
            self.evict_if_needed();
        }
    }

    pub fn remove_for_server(&mut self, server_id: &str) {
        self.entries.retain(|k, _| k.server_id != server_id);
        self.order.retain(|k| k.server_id != server_id);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }
}

/// Detects the GPUI [`ImageFormat`] for remote file bytes using MIME, magic bytes, and extension.
/// Returns `None` for formats GPUI cannot decode natively (e.g. AVIF) so callers can fall back cleanly.
pub fn detect_gpui_image_format(content_type: &str, path: &str, bytes: &[u8]) -> Option<ImageFormat> {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        "image/png" => return Some(ImageFormat::Png),
        "image/jpeg" | "image/jpg" => return Some(ImageFormat::Jpeg),
        "image/gif" => return Some(ImageFormat::Gif),
        "image/webp" => return Some(ImageFormat::Webp),
        "image/svg+xml" | "image/svg" => return Some(ImageFormat::Svg),
        "image/bmp" | "image/x-ms-bmp" => return Some(ImageFormat::Bmp),
        "image/x-icon" | "image/vnd.microsoft.icon" => return Some(ImageFormat::Ico),
        "image/tiff" => return Some(ImageFormat::Tiff),
        _ => {}
    }

    // Magic bytes fallback
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(ImageFormat::Png);
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(ImageFormat::Jpeg);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(ImageFormat::Gif);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(ImageFormat::Webp);
    }
    if bytes.starts_with(b"BM") {
        return Some(ImageFormat::Bmp);
    }
    if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        return Some(ImageFormat::Ico);
    }
    if let Ok(head) = std::str::from_utf8(&bytes[..bytes.len().min(512)]) {
        let lower = head.trim_start().to_ascii_lowercase();
        if lower.starts_with("<svg") || (lower.starts_with("<?xml") && lower.contains("<svg")) {
            return Some(ImageFormat::Svg);
        }
    }

    // Extension fallback
    let clean_path = path.split(['?', '#']).next().unwrap_or(path);
    let ext = clean_path.rsplit('.').next()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some(ImageFormat::Png),
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "gif" => Some(ImageFormat::Gif),
        "webp" => Some(ImageFormat::Webp),
        "svg" => Some(ImageFormat::Svg),
        "bmp" => Some(ImageFormat::Bmp),
        "ico" => Some(ImageFormat::Ico),
        "tif" | "tiff" => Some(ImageFormat::Tiff),
        _ => None,
    }
}

/// Decodes raw image bytes (PNG/JPEG/GIF/WebP/BMP/ICO/TIFF/SVG) into a GPUI [`RenderImage`]
/// together with its natural pixel `(width, height)`.
pub fn decode_render_image(
    content_type: &str,
    path: &str,
    bytes: &[u8],
    svg_renderer: SvgRenderer,
) -> Option<(Arc<RenderImage>, f32, f32)> {
    let format = detect_gpui_image_format(content_type, path, bytes)?;
    let rendered = if format == ImageFormat::Svg {
        svg_renderer
            .render_single_frame(bytes, 1.0)
            .ok()?
    } else {
        Image::from_bytes(format, bytes.to_vec())
            .to_image_data(svg_renderer)
            .ok()?
    };
    let size = rendered.size(0);
    let w = (size.width.0 as f32).max(1.0);
    let h = (size.height.0 as f32).max(1.0);
    Some((rendered, w, h))
}

pub type OpenFileCallback = Rc<dyn Fn(FileViewerRequest, &mut Window, &mut App)>;
pub type RequestInlineImageCallback = Rc<dyn Fn(InlineImageKey, &mut App)>;

pub struct MarkdownRenderContext<'a> {
    pub id_prefix: String,
    pub server_id: String,
    pub base_cwd: Option<String>,
    pub base_file: Option<String>,
    pub locale: Locale,
    pub mono_font: SharedString,
    pub image_cache: &'a RefCell<InlineImageCache>,
    pub on_open_file: OpenFileCallback,
    pub on_request_image: RequestInlineImageCallback,
}

/// Renders a parsed [`MdDocument`] into GPUI elements matching the active theme palette.
pub fn render_markdown_document(
    doc: &MdDocument,
    md_ctx: &MarkdownRenderContext<'_>,
    cx: &mut App,
) -> AnyElement {
    let mut root = v_flex().w_full().min_w(px(0.0)).gap_2();
    for (pos, &block_idx) in doc.root.iter().enumerate() {
        root = root.child(render_block(
            doc,
            block_idx,
            &format!("{}-r{pos}", md_ctx.id_prefix),
            0,
            md_ctx,
            cx,
        ));
    }
    root.into_any_element()
}

fn render_block(
    doc: &MdDocument,
    block_idx: u32,
    node_id: &str,
    depth: usize,
    md_ctx: &MarkdownRenderContext<'_>,
    cx: &mut App,
) -> AnyElement {
    if depth >= MAX_BLOCK_DEPTH {
        return div().into_any_element();
    }
    let Some(block) = doc.blocks.get(block_idx as usize) else {
        return div().into_any_element();
    };

    match block {
        MdBlock::Heading { level, runs } => {
            let (font_px, bottom_border) = match level {
                1 => (20.0, true),
                2 => (17.0, true),
                3 => (15.0, false),
                4 => (14.0, false),
                _ => (13.0, false),
            };
            let mut el = div()
                .w_full()
                .min_w(px(0.0))
                .pt_1()
                .text_size(px(font_px))
                .font_weight(FontWeight::BOLD)
                .text_color(cx.theme().foreground);
            if bottom_border {
                el = el
                    .pb_1()
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.6));
            }
            el.child(render_inline_runs(runs, node_id, md_ctx, cx))
                .into_any_element()
        }

        MdBlock::Paragraph { runs } => div()
            .w_full()
            .min_w(px(0.0))
            .text_sm()
            .text_color(cx.theme().foreground)
            .child(render_inline_runs(runs, node_id, md_ctx, cx))
            .into_any_element(),

        MdBlock::Image { alt, src } => render_image_block(alt, src, node_id, md_ctx, cx),

        MdBlock::CodeBlock { lang, code } => {
            let lang_label: SharedString = lang
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("code")
                .to_string()
                .into();
            let code_for_copy = code.clone();
            let code_text: SharedString = code.clone().into();
            v_flex()
                .w_full()
                .min_w(px(0.0))
                .rounded(px(6.0))
                .bg(cx.theme().secondary.opacity(0.55))
                .border_1()
                .border_color(cx.theme().border)
                .overflow_hidden()
                .child(
                    h_flex()
                        .w_full()
                        .px_2p5()
                        .py_1()
                        .items_center()
                        .justify_between()
                        .bg(cx.theme().tab_bar.opacity(0.85))
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().muted_foreground)
                                .child(lang_label),
                        )
                        .child(
                            Button::new(SharedString::from(format!("{node_id}-copy")))
                                .xsmall()
                                .ghost()
                                .icon(IconName::Copy)
                                .label(md_ctx.locale.t("复制", "Copy"))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        code_for_copy.clone(),
                                    ));
                                }),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("{node_id}-code-scroll")))
                        .w_full()
                        .overflow_x_scrollbar()
                        .p_2p5()
                        .child(
                            div()
                                .font_family(md_ctx.mono_font.clone())
                                .text_xs()
                                .text_color(cx.theme().foreground)
                                .child(code_text),
                        ),
                )
                .into_any_element()
        }

        MdBlock::BlockQuote { children } => {
            let mut quote = v_flex()
                .w_full()
                .min_w(px(0.0))
                .pl_3()
                .py_1()
                .gap_1p5()
                .rounded(px(4.0))
                .bg(cx.theme().secondary.opacity(0.28))
                .border_l_2()
                .border_color(cx.theme().primary.opacity(0.65));
            for (pos, &child_idx) in children.iter().enumerate() {
                quote = quote.child(render_block(
                    doc,
                    child_idx,
                    &format!("{node_id}-q{pos}"),
                    depth + 1,
                    md_ctx,
                    cx,
                ));
            }
            quote.into_any_element()
        }

        MdBlock::List {
            ordered,
            start,
            items,
        } => {
            let mut list = v_flex().w_full().min_w(px(0.0)).gap_1().pl_2();
            for (idx, item) in items.iter().enumerate() {
                let marker: SharedString = match item.checked {
                    Some(true) => "☑".into(),
                    Some(false) => "☐".into(),
                    None if *ordered => format!("{}.", start.saturating_add(idx as u64)).into(),
                    None => "•".into(),
                };
                let mut content = v_flex().flex_1().min_w(px(0.0)).gap_1();
                for (cpos, &child_idx) in item.children.iter().enumerate() {
                    content = content.child(render_block(
                        doc,
                        child_idx,
                        &format!("{node_id}-li{idx}-c{cpos}"),
                        depth + 1,
                        md_ctx,
                        cx,
                    ));
                }
                list = list.child(
                    h_flex()
                        .w_full()
                        .min_w(px(0.0))
                        .items_start()
                        .gap_2()
                        .child(
                            div()
                                .flex_shrink_0()
                                .min_w(px(18.0))
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(marker),
                        )
                        .child(content),
                );
            }
            list.into_any_element()
        }

        MdBlock::Table {
            alignments,
            headers,
            rows,
        } => {
            let col_count = headers
                .len()
                .max(rows.iter().map(Vec::len).max().unwrap_or(0));
            if col_count == 0 {
                return div().into_any_element();
            }

            let mut table = v_flex()
                .w_full()
                .rounded(px(6.0))
                .border_1()
                .border_color(cx.theme().border)
                .overflow_hidden();

            if !headers.is_empty() {
                let mut head_row = h_flex()
                    .w_full()
                    .bg(cx.theme().secondary.opacity(0.65))
                    .border_b_1()
                    .border_color(cx.theme().border);
                for col in 0..col_count {
                    let align = alignments.get(col).copied().unwrap_or(MdAlign::None);
                    let cell_runs = headers.get(col).map(|c| c.runs.as_slice()).unwrap_or(&[]);
                    head_row = head_row.child(render_table_cell(
                        cell_runs,
                        align,
                        true,
                        col > 0,
                        &format!("{node_id}-th{col}"),
                        md_ctx,
                        cx,
                    ));
                }
                table = table.child(head_row);
            }

            for (r_idx, row) in rows.iter().enumerate() {
                let mut row_el = h_flex().w_full();
                if r_idx > 0 {
                    row_el = row_el.border_t_1().border_color(cx.theme().border.opacity(0.65));
                }
                if r_idx % 2 == 1 {
                    row_el = row_el.bg(cx.theme().secondary.opacity(0.2));
                }
                for col in 0..col_count {
                    let align = alignments.get(col).copied().unwrap_or(MdAlign::None);
                    let cell_runs = row.get(col).map(|c| c.runs.as_slice()).unwrap_or(&[]);
                    row_el = row_el.child(render_table_cell(
                        cell_runs,
                        align,
                        false,
                        col > 0,
                        &format!("{node_id}-r{r_idx}-c{col}"),
                        md_ctx,
                        cx,
                    ));
                }
                table = table.child(row_el);
            }

            div()
                .id(SharedString::from(format!("{node_id}-table-scroll")))
                .w_full()
                .overflow_x_scrollbar()
                .child(table)
                .into_any_element()
        }

        MdBlock::ThematicBreak => div()
            .w_full()
            .h(px(1.0))
            .my_1()
            .bg(cx.theme().border)
            .into_any_element(),
    }
}

fn render_table_cell(
    runs: &[MdRun],
    align: MdAlign,
    is_header: bool,
    left_border: bool,
    cell_id: &str,
    md_ctx: &MarkdownRenderContext<'_>,
    cx: &App,
) -> AnyElement {
    let mut cell = h_flex()
        .flex_1()
        .min_w(px(90.0))
        .px_2p5()
        .py_1p5()
        .text_xs()
        .text_color(cx.theme().foreground);
    if is_header {
        cell = cell.font_weight(FontWeight::SEMIBOLD);
    }
    if left_border {
        cell = cell.border_l_1().border_color(cx.theme().border.opacity(0.65));
    }
    cell = match align {
        MdAlign::Center => cell.justify_center(),
        MdAlign::Right => cell.justify_end(),
        MdAlign::Left | MdAlign::None => cell.justify_start(),
    };
    cell.child(render_inline_runs(runs, cell_id, md_ctx, cx))
        .into_any_element()
}

fn render_inline_runs(
    runs: &[MdRun],
    node_id: &str,
    md_ctx: &MarkdownRenderContext<'_>,
    cx: &App,
) -> AnyElement {
    if runs.is_empty() {
        return div().into_any_element();
    }

    let theme = cx.theme();
    let mut text = String::new();
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut click_ranges: Vec<Range<usize>> = Vec::new();
    let mut click_actions: Vec<MarkdownLinkAction> = Vec::new();

    for run in runs {
        if run.text.is_empty() {
            continue;
        }
        let start = text.len();
        text.push_str(&run.text);
        let end = text.len();
        let range = start..end;

        let resolved_action = run.link.as_deref().and_then(|url| {
            resolve_markdown_link_action(
                run.link_kind,
                url,
                &md_ctx.server_id,
                md_ctx.base_cwd.as_deref(),
                md_ctx.base_file.as_deref(),
            )
        });

        let mut style = HighlightStyle::default();
        let mut has_style = false;

        if run.bold {
            style.font_weight = Some(FontWeight::BOLD);
            has_style = true;
        }
        if run.italic {
            style.font_style = Some(FontStyle::Italic);
            has_style = true;
        }
        if run.strikethrough {
            style.strikethrough = Some(StrikethroughStyle {
                thickness: px(1.0),
                color: None,
            });
            has_style = true;
        }
        if run.code {
            style.background_color = Some(theme.secondary.opacity(0.85));
            has_style = true;
        }
        if let Some(action) = resolved_action {
            style.color = Some(theme.primary);
            style.underline = Some(UnderlineStyle {
                thickness: px(1.0),
                color: None,
                wavy: false,
            });
            has_style = true;
            click_ranges.push(range.clone());
            click_actions.push(action);
        }

        if has_style {
            highlights.push((range, style));
        }
    }

    let styled = if highlights.is_empty() {
        StyledText::new(text)
    } else {
        StyledText::new(text).with_highlights(highlights)
    };

    if click_ranges.is_empty() {
        styled.into_any_element()
    } else {
        let on_open_file = md_ctx.on_open_file.clone();
        InteractiveText::new(SharedString::from(format!("{node_id}-txt")), styled)
            .on_click(click_ranges, move |range_ix, window, cx| {
                let Some(action) = click_actions.get(range_ix) else {
                    return;
                };
                match action {
                    MarkdownLinkAction::External(url) => {
                        if is_safe_external_open_url(url) {
                            let _ = open::that_detached(url);
                        }
                    }
                    MarkdownLinkAction::LocalFile(req) => {
                        (on_open_file)(req.clone(), window, cx);
                    }
                }
            })
            .into_any_element()
    }
}

fn render_image_block(
    alt: &str,
    src: &str,
    node_id: &str,
    md_ctx: &MarkdownRenderContext<'_>,
    cx: &mut App,
) -> AnyElement {
    let fallback_label: SharedString = if alt.trim().is_empty() {
        format!("[{src}]").into()
    } else {
        format!("[{alt}]").into()
    };

    // Defensive check: NEVER auto-fetch external http(s):// images even if constructed manually.
    if !matches!(classify_link(src), Some((MdLinkKind::LocalFile, _))) {
        let external_url = is_safe_external_open_url(src).then(|| src.trim().to_string());
        let mut el = div()
            .id(SharedString::from(format!("{node_id}-ext-img")))
            .text_sm()
            .text_color(cx.theme().primary)
            .underline();
        if let Some(url) = external_url {
            el = el.cursor_pointer().on_click(move |_, _, _| {
                let _ = open::that_detached(&url);
            });
        }
        return el.child(fallback_label).into_any_element();
    }

    let target = parse_file_link_target(src);
    let open_req = FileViewerRequest {
        server_id: md_ctx.server_id.clone(),
        raw_path: target.raw_path.clone(),
        base_cwd: md_ctx.base_cwd.clone(),
        base_file: md_ctx.base_file.clone(),
        line_start: target.line_start,
        line_end: target.line_end,
    };

    let key = InlineImageKey {
        server_id: md_ctx.server_id.clone(),
        src: target.raw_path,
        base_cwd: md_ctx.base_cwd.clone(),
        base_file: md_ctx.base_file.clone(),
    };

    let lookup = md_ctx.image_cache.borrow_mut().get_or_begin(&key);
    let state = match lookup {
        InlineImageLookup::StartFetch => {
            (md_ctx.on_request_image)(key, cx);
            CachedInlineImage::Loading
        }
        InlineImageLookup::Cached(cached) => cached,
    };

    let on_open = md_ctx.on_open_file.clone();
    match state {
        CachedInlineImage::Ready {
            image,
            natural_width,
            natural_height,
        } => {
            let scale = (MAX_INLINE_IMAGE_HEIGHT_PX / natural_height).min(1.0);
            let display_w = (natural_width * scale).max(1.0);
            let display_h = (natural_height * scale).max(1.0);
            div()
                .id(SharedString::from(format!("{node_id}-img")))
                .cursor_pointer()
                .p_1()
                .rounded(px(6.0))
                .bg(cx.theme().secondary.opacity(0.35))
                .border_1()
                .border_color(cx.theme().border)
                .hover(|s| s.border_color(cx.theme().primary))
                .on_click(move |_, window, cx| {
                    (on_open)(open_req.clone(), window, cx);
                })
                .child(
                    img(ImageSource::Render(image))
                        .w(px(display_w))
                        .h(px(display_h))
                        .max_w_full()
                        .max_h(px(MAX_INLINE_IMAGE_HEIGHT_PX))
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element()
        }
        CachedInlineImage::Loading => div()
            .id(SharedString::from(format!("{node_id}-img-loading")))
            .cursor_pointer()
            .px_2()
            .py_1()
            .rounded(px(4.0))
            .bg(cx.theme().secondary.opacity(0.45))
            .border_1()
            .border_color(cx.theme().border)
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .on_click(move |_, window, cx| {
                (on_open)(open_req.clone(), window, cx);
            })
            .child(SharedString::from(format!(
                "{} {fallback_label}",
                md_ctx.locale.t("正在加载图片", "Loading image")
            )))
            .into_any_element(),
        CachedInlineImage::Failed => div()
            .id(SharedString::from(format!("{node_id}-img-fallback")))
            .cursor_pointer()
            .text_sm()
            .text_color(cx.theme().primary)
            .underline()
            .on_click(move |_, window, cx| {
                (on_open)(open_req.clone(), window, cx);
            })
            .child(fallback_label)
            .into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(src: &str) -> InlineImageKey {
        InlineImageKey {
            server_id: "srv-1".into(),
            src: src.into(),
            base_cwd: Some("/repo".into()),
            base_file: None,
        }
    }

    #[test]
    fn inline_image_cache_deduplicates_and_evicts_lru() {
        let mut cache = InlineImageCache::with_capacity(2);
        let k1 = key("a.png");
        let k2 = key("b.png");
        let k3 = key("c.png");

        assert!(matches!(cache.get_or_begin(&k1), InlineImageLookup::StartFetch));
        assert!(matches!(
            cache.get_or_begin(&k1),
            InlineImageLookup::Cached(CachedInlineImage::Loading)
        ));
        assert!(matches!(cache.get_or_begin(&k2), InlineImageLookup::StartFetch));
        assert_eq!(cache.len(), 2);

        // Touch k1 so k2 becomes least-recently-used
        assert!(matches!(
            cache.get_or_begin(&k1),
            InlineImageLookup::Cached(CachedInlineImage::Loading)
        ));

        // Adding k3 evicts k2 (keeping k1 and k3)
        assert!(matches!(cache.get_or_begin(&k3), InlineImageLookup::StartFetch));
        assert_eq!(cache.len(), 2);
        assert!(matches!(
            cache.get_or_begin(&k1),
            InlineImageLookup::Cached(CachedInlineImage::Loading)
        ));
        // k2 was evicted so requesting it again starts a fresh fetch
        assert!(matches!(cache.get_or_begin(&k2), InlineImageLookup::StartFetch));
    }

    #[test]
    fn detect_gpui_image_format_handles_mime_magic_and_extension() {
        assert_eq!(
            detect_gpui_image_format("image/png", "x", &[]),
            Some(ImageFormat::Png)
        );
        assert_eq!(
            detect_gpui_image_format("image/svg+xml; charset=utf-8", "x", &[]),
            Some(ImageFormat::Svg)
        );
        assert_eq!(
            detect_gpui_image_format("application/octet-stream", "x", b"\x89PNG\r\n\x1a\nrest"),
            Some(ImageFormat::Png)
        );
        assert_eq!(
            detect_gpui_image_format("application/octet-stream", "photo.webp", &[]),
            Some(ImageFormat::Webp)
        );
        assert_eq!(
            detect_gpui_image_format("image/avif", "photo.avif", &[]),
            None
        );
    }

    #[test]
    fn is_safe_external_open_url_rejects_dangerous_schemes() {
        assert!(is_safe_external_open_url("https://example.com/a"));
        assert!(is_safe_external_open_url("HTTP://EXAMPLE.COM"));
        assert!(is_safe_external_open_url("mailto:hi@example.com"));
        assert!(!is_safe_external_open_url("file:///etc/passwd"));
        assert!(!is_safe_external_open_url("javascript:alert(1)"));
        assert!(!is_safe_external_open_url("https://"));
        assert!(!is_safe_external_open_url("https://example.com/\nfoo"));
    }
}
