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
            && trimmed
                .get(..scheme.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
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
    /// Cache is full of entries active in the current render pass; render a clickable
    /// `[alt]` chip without evicting active entries or triggering an eviction/re-fetch loop.
    Overflow,
}

struct InlineImageEntry {
    state: CachedInlineImage,
    last_seen_epoch: u64,
}

/// Bounded in-memory LRU cache for Markdown `MdBlock::Image` thumbnails.
///
/// Tracks `render_epoch` (advanced once per frame via [`Self::begin_render_pass`]) so
/// rendering more than `capacity` distinct images in a single frame degrades overflow images
/// to clickable `[alt]` chips instead of evicting active entries and thrashing in an infinite
/// HTTP re-fetch loop.
pub struct InlineImageCache {
    capacity: usize,
    render_epoch: u64,
    entries: HashMap<InlineImageKey, InlineImageEntry>,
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
            render_epoch: 1,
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

    /// Advances the render-pass epoch so entries no longer mounted in the current frame
    /// become eligible for LRU eviction while entries seen in this frame stay pinned.
    pub fn begin_render_pass(&mut self) {
        self.render_epoch = self.render_epoch.wrapping_add(1).max(1);
    }

    fn touch(&mut self, key: &InlineImageKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone());
    }

    /// Evicts one least-recently-used entry that was NOT seen in the current render pass.
    /// Returns `true` if a stale entry was evicted, or `false` if every cached entry is active
    /// in the current render pass.
    fn evict_one_inactive(&mut self) -> bool {
        let Some(pos) = self.order.iter().position(|k| {
            self.entries
                .get(k)
                .is_none_or(|e| e.last_seen_epoch != self.render_epoch)
        }) else {
            return false;
        };
        if let Some(evicted) = self.order.remove(pos) {
            self.entries.remove(&evicted);
            return true;
        }
        false
    }

    /// Looks up `key`. If absent and capacity allows (either under cap or by evicting an entry
    /// from an earlier render pass), records `Loading` and returns [`InlineImageLookup::StartFetch`].
    /// If the cache is full of entries already active in the current render pass, returns
    /// [`InlineImageLookup::Overflow`] so callers render a clickable `[alt]` chip without thrashing.
    pub fn get_or_begin(&mut self, key: &InlineImageKey) -> InlineImageLookup {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_seen_epoch = self.render_epoch;
            let state = entry.state.clone();
            self.touch(key);
            return InlineImageLookup::Cached(state);
        }
        if self.entries.len() >= self.capacity && !self.evict_one_inactive() {
            return InlineImageLookup::Overflow;
        }
        self.entries.insert(
            key.clone(),
            InlineImageEntry {
                state: CachedInlineImage::Loading,
                last_seen_epoch: self.render_epoch,
            },
        );
        self.order.push_back(key.clone());
        InlineImageLookup::StartFetch
    }

    /// Completes an in-flight inline image load in-place if `key` is still present in the cache.
    /// Never re-inserts an already-evicted key (preventing cascading eviction loops).
    pub fn finish(&mut self, key: &InlineImageKey, decoded: Option<(Arc<RenderImage>, f32, f32)>) {
        let Some(entry) = self.entries.get_mut(key) else {
            return;
        };
        entry.state = match decoded {
            Some((image, natural_width, natural_height)) => CachedInlineImage::Ready {
                image,
                natural_width,
                natural_height,
            },
            None => CachedInlineImage::Failed,
        };
    }

    /// Clears all `Failed` entries (and optionally all entries associated with `base_file`)
    /// for `server_id` so manual Refresh retries failed or updated inline images.
    pub fn invalidate_for_refresh(&mut self, server_id: &str, base_file: Option<&str>) {
        self.entries.retain(|k, v| {
            if k.server_id != server_id {
                return true;
            }
            if matches!(v.state, CachedInlineImage::Failed) {
                return false;
            }
            if let Some(bf) = base_file
                && k.base_file.as_deref() == Some(bf)
            {
                return false;
            }
            true
        });
        let entries = &self.entries;
        self.order.retain(|k| entries.contains_key(k));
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
                                .whitespace_nowrap()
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
        InlineImageLookup::Overflow => CachedInlineImage::Failed,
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
    fn inline_image_cache_deduplicates_and_evicts_lru_across_render_passes() {
        let mut cache = InlineImageCache::with_capacity(2);
        let k1 = key("a.png");
        let k2 = key("b.png");
        let k3 = key("c.png");

        // Render pass 1: load k1 and k2
        cache.begin_render_pass();
        assert!(matches!(cache.get_or_begin(&k1), InlineImageLookup::StartFetch));
        assert!(matches!(
            cache.get_or_begin(&k1),
            InlineImageLookup::Cached(CachedInlineImage::Loading)
        ));
        assert!(matches!(cache.get_or_begin(&k2), InlineImageLookup::StartFetch));
        assert_eq!(cache.len(), 2);

        // Render pass 2: k1 is still mounted while k2 is no longer rendered; adding k3 evicts k2
        cache.begin_render_pass();
        assert!(matches!(
            cache.get_or_begin(&k1),
            InlineImageLookup::Cached(CachedInlineImage::Loading)
        ));
        assert!(matches!(cache.get_or_begin(&k3), InlineImageLookup::StartFetch));
        assert_eq!(cache.len(), 2);
        assert!(matches!(
            cache.get_or_begin(&k1),
            InlineImageLookup::Cached(CachedInlineImage::Loading)
        ));

        // Late completion for evicted k2 must NOT re-insert k2 or evict active entries
        cache.finish(&k2, None);
        assert_eq!(cache.len(), 2);

        // Render pass 3: only k2 is requested (k1 and k3 are now stale), so k2 fetches again
        cache.begin_render_pass();
        assert!(matches!(cache.get_or_begin(&k2), InlineImageLookup::StartFetch));
    }

    #[test]
    fn inline_image_cache_over_capacity_in_same_pass_degrades_without_thrash_and_clears_failed_on_refresh() {
        let mut cache = InlineImageCache::default();
        let total = DEFAULT_INLINE_IMAGE_CACHE_CAPACITY + 12; // 60 > 48
        let keys: Vec<InlineImageKey> = (0..total).map(|i| key(&format!("img-{i}.png"))).collect();

        // Render pass 1: first 48 start fetch, remaining 12 return Overflow (no eviction!)
        cache.begin_render_pass();
        let mut started = 0;
        let mut overflowed = 0;
        for k in &keys {
            match cache.get_or_begin(k) {
                InlineImageLookup::StartFetch => started += 1,
                InlineImageLookup::Overflow => overflowed += 1,
                InlineImageLookup::Cached(_) => panic!("unexpected cache hit on first pass"),
            }
        }
        assert_eq!(started, DEFAULT_INLINE_IMAGE_CACHE_CAPACITY);
        assert_eq!(overflowed, 12);
        assert_eq!(cache.len(), DEFAULT_INLINE_IMAGE_CACHE_CAPACITY);

        // Simulate image 0 failing to load
        cache.finish(&keys[0], None);

        // Render pass 2 with the exact same 60 images: ZERO re-fetches, ZERO evictions!
        cache.begin_render_pass();
        let mut refetch_count = 0;
        let mut pass2_overflow = 0;
        for k in &keys {
            match cache.get_or_begin(k) {
                InlineImageLookup::StartFetch => refetch_count += 1,
                InlineImageLookup::Overflow => pass2_overflow += 1,
                InlineImageLookup::Cached(_) => {}
            }
        }
        assert_eq!(refetch_count, 0, "must never thrash/re-fetch when >48 images render concurrently");
        assert_eq!(pass2_overflow, 12);
        assert!(matches!(
            cache.get_or_begin(&keys[0]),
            InlineImageLookup::Cached(CachedInlineImage::Failed)
        ));

        // Manual refresh clears Failed entries (and entries scoped to refreshed base_file)
        // for the target server while retaining healthy entries for other files/servers.
        let mut md_key = key("diagram.png");
        md_key.base_file = Some("/repo/docs/guide.md".into());
        let mut other_md_key = key("other-diagram.png");
        other_md_key.base_file = Some("/repo/docs/other.md".into());
        let mut other_srv_key = key("remote-broken.png");
        other_srv_key.server_id = "srv-2".into();
        other_srv_key.base_file = Some("/repo/docs/guide.md".into());

        cache.begin_render_pass();
        // Pin keys[0] (Failed) in this pass, then insert md_key, other_md_key, and other_srv_key
        // by evicting 3 stale entries from pass 2.
        assert!(matches!(
            cache.get_or_begin(&keys[0]),
            InlineImageLookup::Cached(CachedInlineImage::Failed)
        ));
        assert!(matches!(cache.get_or_begin(&md_key), InlineImageLookup::StartFetch));
        assert!(matches!(
            cache.get_or_begin(&other_md_key),
            InlineImageLookup::StartFetch
        ));
        assert!(matches!(
            cache.get_or_begin(&other_srv_key),
            InlineImageLookup::StartFetch
        ));
        cache.finish(&other_srv_key, None);
        assert_eq!(cache.len(), DEFAULT_INLINE_IMAGE_CACHE_CAPACITY);

        cache.invalidate_for_refresh("srv-1", Some("/repo/docs/guide.md"));
        // Only keys[0] (Failed on srv-1) and md_key (matching base_file on srv-1) are cleared.
        assert_eq!(cache.len(), DEFAULT_INLINE_IMAGE_CACHE_CAPACITY - 2);
        assert!(matches!(
            cache.get_or_begin(&other_md_key),
            InlineImageLookup::Cached(CachedInlineImage::Loading)
        ));
        assert!(matches!(
            cache.get_or_begin(&other_srv_key),
            InlineImageLookup::Cached(CachedInlineImage::Failed)
        ));
        assert!(matches!(
            cache.get_or_begin(&keys[0]),
            InlineImageLookup::StartFetch
        ));
        assert!(matches!(
            cache.get_or_begin(&md_key),
            InlineImageLookup::StartFetch
        ));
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
    fn is_safe_external_open_url_rejects_dangerous_and_non_ascii_inputs_without_panic() {
        assert!(is_safe_external_open_url("https://example.com/a"));
        assert!(is_safe_external_open_url("HTTP://EXAMPLE.COM"));
        assert!(is_safe_external_open_url("mailto:hi@example.com"));
        assert!(!is_safe_external_open_url("file:///etc/passwd"));
        assert!(!is_safe_external_open_url("javascript:alert(1)"));
        assert!(!is_safe_external_open_url("https://"));
        assert!(!is_safe_external_open_url("https://example.com/\nfoo"));
        // Non-ASCII inputs that cross byte indices 7/8 must never panic
        assert!(!is_safe_external_open_url("中文:test"));
        assert!(!is_safe_external_open_url("中文文件名.md"));
        assert!(!is_safe_external_open_url("🔥https://example.com"));
    }
}
