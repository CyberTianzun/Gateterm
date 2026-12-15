//! 把 `gateterm-cloud-client::ops` 与 `gateterm-client-core::term` 用 UniFFI 导出给移动端(Android 现在、iOS 将来)。
//!
//! 只做类型转换:账号逻辑、吊销规则、凭据文件都在 `ops` 里,终端状态机在 `client-core` 里,三端行为因此一致。
//! 错误只给错误码,文案由 App 按自己的语言生成。

uniffi::setup_scaffolding!();

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gateterm_client_core::clipboard::{
    ClipboardEvent, encode_osc5522_paste_offer, encode_osc5522_read_reply,
};
use gateterm_client_core::graphics::ViewportImage;
use gateterm_client_core::keyboard::{KeyEventKind, KeyInput};
use gateterm_client_core::manual_path;
use gateterm_client_core::markdown::{
    self, FileLinkTarget, MdAlign, MdBlock, MdDocument, MdLinkKind, MdListItem, MdRun, MdTableCell,
};
use gateterm_client_core::term::{ClientTerm, ClientTermState};
use gateterm_cloud_client::ops::{self, OpsError};
use gateterm_cloud_client::{ClientKind, CloudClient, CloudError, CodePurpose};

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum CloudFfiError {
    #[error("not logged in")]
    NotLoggedIn,
    #[error("unauthorized")]
    Unauthorized,
    #[error("rate limited")]
    RateLimited { retry_after: Option<u64> },
    #[error("api error: {code}")]
    Api { code: String },
    #[error("unreachable: {reason}")]
    Unreachable { reason: String },
    /// `reason` is diagnostic only (e.g. a local I/O failure reading/writing `cloud.json`)
    /// and must not be shown to end users as-is; it is not localized and may leak local paths.
    #[error("local error: {reason}")]
    Local { reason: String },
}

impl From<CloudError> for CloudFfiError {
    fn from(e: CloudError) -> Self {
        match e {
            CloudError::Unauthorized => Self::Unauthorized,
            CloudError::RateLimited { retry_after } => Self::RateLimited { retry_after },
            CloudError::Api { code, .. } => Self::Api { code },
            CloudError::Unreachable(reason) => Self::Unreachable { reason },
        }
    }
}

impl From<OpsError> for CloudFfiError {
    fn from(e: OpsError) -> Self {
        match e {
            OpsError::NotLoggedIn => Self::NotLoggedIn,
            OpsError::Local(reason) => Self::Local { reason },
            OpsError::Cloud(e) => e.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum Purpose {
    Register,
    Reset,
}

impl From<Purpose> for CodePurpose {
    fn from(p: Purpose) -> Self {
        match p {
            Purpose::Register => CodePurpose::Register,
            Purpose::Reset => CodePurpose::Reset,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct CloudStatus {
    pub email: String,
    pub url: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct PushConfig {
    pub platform: String,
    pub app_key: Option<String>,
}

/// A Cloud account on one device. `cred_path` is supplied by the App (Android: `filesDir/cloud.json`).
#[derive(uniffi::Object)]
pub struct CloudAccount {
    path: PathBuf,
    label: String,
}

#[uniffi::export(async_runtime = "tokio")]
impl CloudAccount {
    #[uniffi::constructor]
    pub fn new(cred_path: String, label: String) -> Arc<Self> {
        Arc::new(Self { path: PathBuf::from(cred_path), label })
    }

    /// Reads the local credential file only; no network access.
    pub fn status(&self) -> Option<CloudStatus> {
        ops::current(&self.path).ok().map(|c| CloudStatus { email: c.email, url: c.url })
    }

    pub async fn request_code(&self, url: String, email: String, purpose: Purpose) -> Result<(), CloudFfiError> {
        CloudClient::new(&url).request_code(&ops::normalize_email(&email), purpose.into()).await?;
        Ok(())
    }

    pub async fn register(&self, url: String, email: String, code: String, password: String) -> Result<CloudStatus, CloudFfiError> {
        let c = ops::register(&self.path, &url, &email, &code, &password, ClientKind::Device, &self.label).await?;
        Ok(CloudStatus { email: c.email, url: c.url })
    }

    pub async fn login(&self, url: String, email: String, password: String) -> Result<CloudStatus, CloudFfiError> {
        let c = ops::login(&self.path, &url, &email, &password, ClientKind::Device, &self.label).await?;
        Ok(CloudStatus { email: c.email, url: c.url })
    }

    /// Complete an Android browser callback. The long-lived token stays in the native credential file.
    pub async fn finish_browser_login(&self, url: String, code: String, verifier: String, redirect_uri: String) -> Result<CloudStatus, CloudFfiError> {
        let client = CloudClient::new(&url);
        let auth = client.exchange_mobile_code(&code, &verifier, &redirect_uri).await?;
        let creds = gateterm_cloud_client::Credentials {
            url: url.trim().trim_end_matches('/').to_string(),
            email: auth.email,
            token: auth.token,
            server_id: None,
        };
        if let Err(error) = gateterm_cloud_client::credentials::save(&self.path, &creds) {
            let _ = client.logout(&creds.token).await;
            return Err(CloudFfiError::Local { reason: error.to_string() });
        }
        Ok(CloudStatus { email: creds.email, url: creds.url })
    }

    pub async fn reset_password(&self, url: String, email: String, code: String, new_password: String) -> Result<(), CloudFfiError> {
        ops::reset_password(&self.path, &url, &email, &code, &new_password).await?;
        Ok(())
    }

    /// Returns true unless Cloud could not be notified (local sign-in state is always cleared).
    pub async fn logout(&self) -> Result<bool, CloudFfiError> {
        Ok(ops::logout(&self.path).await?.is_none())
    }

    pub async fn request_delete_code(&self) -> Result<String, CloudFfiError> {
        Ok(ops::request_delete_code(&self.path).await?)
    }

    pub async fn delete_account(&self, password: String, code: String) -> Result<(), CloudFfiError> {
        ops::delete_account(&self.path, &password, &code).await?;
        Ok(())
    }

    pub async fn register_push_target(&self, platform: String, token: String) -> Result<(), CloudFfiError> {
        ops::register_push_target(&self.path, &platform, &token).await?;
        Ok(())
    }

    pub async fn push_config(&self) -> Result<PushConfig, CloudFfiError> {
        let config = ops::push_config(&self.path).await?;
        Ok(PushConfig { platform: config.platform, app_key: config.app_key })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct TermState {
    pub cols: u32,
    pub rows: u32,
    pub cursor_x: u32,
    pub cursor_y: u32,
    pub cursor_visible: bool,
    pub application_cursor: bool,
    pub bracketed_paste: bool,
    pub modify_other_keys: u8,
    pub kitty_keyboard_flags: u8,
    pub kitty_clipboard_paste_mode: bool,
    pub scroll_offset: u32,
    pub max_scroll_offset: u32,
    pub mouse_tracking: bool,
    pub alt_screen: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FfiColRange {
    pub start: u32,
    pub end: u32,
}

impl From<ClientTermState> for TermState {
    fn from(s: ClientTermState) -> Self {
        Self {
            cols: s.cols,
            rows: s.rows,
            cursor_x: s.cursor_x,
            cursor_y: s.cursor_y,
            cursor_visible: s.cursor_visible,
            application_cursor: s.application_cursor,
            bracketed_paste: s.bracketed_paste,
            modify_other_keys: s.modify_other_keys,
            kitty_keyboard_flags: s.kitty_keyboard_flags,
            kitty_clipboard_paste_mode: s.kitty_clipboard_paste_mode,
            scroll_offset: s.scroll_offset,
            max_scroll_offset: s.max_scroll_offset,
            mouse_tracking: s.mouse_tracking,
            alt_screen: s.alt_screen,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiClipboardEvent {
    Write { mime: String, data: Vec<u8> },
    ReadRequest { mimes: Vec<String> },
}

impl From<ClipboardEvent> for FfiClipboardEvent {
    fn from(ev: ClipboardEvent) -> Self {
        match ev {
            ClipboardEvent::Write { mime, data } => Self::Write { mime, data },
            ClipboardEvent::ReadRequest { mimes } => Self::ReadRequest { mimes },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiViewportImage {
    pub image_id: u32,
    pub placement_id: u32,
    pub col: u32,
    pub row: i32,
    pub cols: u32,
    pub rows: u32,
    pub z_index: i32,
    pub width_px: u32,
    pub height_px: u32,
    pub rgba: Vec<u8>,
}

impl From<ViewportImage> for FfiViewportImage {
    fn from(img: ViewportImage) -> Self {
        Self {
            image_id: img.image_id,
            placement_id: img.placement_id,
            col: img.col,
            row: img.row,
            cols: img.cols,
            rows: img.rows,
            z_index: img.z_index,
            width_px: img.width_px,
            height_px: img.height_px,
            rgba: (*img.rgba).clone(),
        }
    }
}

/// 基于 `alacritty_terminal` 的客户端终端内核，供 Android / iOS 渲染层共用。
#[derive(uniffi::Object)]
pub struct TermEngine {
    inner: Mutex<ClientTerm>,
}

#[uniffi::export]
impl TermEngine {
    #[uniffi::constructor]
    pub fn new(cols: u32, rows: u32, max_scrollback: u32) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(ClientTerm::new(
                cols.min(u16::MAX as u32) as u16,
                rows.min(u16::MAX as u32) as u16,
                max_scrollback as usize,
            )),
        })
    }

    pub fn state(&self) -> TermState {
        self.inner.lock().unwrap().state().into()
    }

    pub fn write(&self, bytes: Vec<u8>) -> TermState {
        self.inner.lock().unwrap().write(&bytes).into()
    }

    pub fn reset(&self) -> TermState {
        self.inner.lock().unwrap().reset().into()
    }

    pub fn resize(&self, cols: u32, rows: u32) -> TermState {
        self.inner
            .lock()
            .unwrap()
            .resize(
                cols.min(u16::MAX as u32) as u16,
                rows.min(u16::MAX as u32) as u16,
            )
            .into()
    }

    pub fn scroll_by(&self, delta: i32) -> TermState {
        self.inner.lock().unwrap().scroll_by(delta).into()
    }

    pub fn scroll_to_bottom(&self) -> TermState {
        self.inner.lock().unwrap().scroll_to_bottom().into()
    }

    pub fn set_max_scrollback(&self, limit: u32) -> TermState {
        self.inner
            .lock()
            .unwrap()
            .set_max_scrollback(limit as usize)
            .into()
    }

    pub fn snapshot_packed(&self) -> Vec<u8> {
        self.inner.lock().unwrap().snapshot_packed()
    }

    pub fn cell_packed(&self, x: u32, y: u32) -> Vec<u8> {
        self.inner
            .lock()
            .unwrap()
            .cell_packed(x as usize, y as usize)
    }

    pub fn hyperlink_at(&self, col: u32, row: u32) -> Option<String> {
        self.inner
            .lock()
            .unwrap()
            .hyperlink_at(col as usize, row as usize)
    }

    pub fn copy_viewport(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> String {
        self.inner.lock().unwrap().copy_viewport(x0, y0, x1, y1)
    }

    pub fn paste_requires_confirmation(&self, text: String) -> bool {
        self.inner.lock().unwrap().paste_requires_confirmation(&text)
    }

    pub fn encode_paste(&self, text: String) -> Vec<u8> {
        self.inner.lock().unwrap().encode_paste(&text)
    }

    pub fn drain_clipboard_events(&self) -> Vec<FfiClipboardEvent> {
        self.inner
            .lock()
            .unwrap()
            .drain_clipboard_events()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    pub fn visible_images(&self) -> Vec<FfiViewportImage> {
        self.inner
            .lock()
            .unwrap()
            .visible_images()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    pub fn encode_osc5522_read_reply(&self, mime: String, data: Vec<u8>) -> Vec<u8> {
        encode_osc5522_read_reply(&mime, &data)
    }

    pub fn encode_osc5522_paste_offer(&self, available_mimes: Vec<String>) -> Vec<u8> {
        let refs: Vec<&str> = available_mimes.iter().map(String::as_str).collect();
        encode_osc5522_paste_offer(&refs)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn encode_key(
        &self,
        key: String,
        codepoint: u32,
        shift: bool,
        alt: bool,
        ctrl: bool,
        is_release: bool,
        server_os: String,
        win32_input_mode: bool,
    ) -> Vec<u8> {
        let kind = if is_release {
            KeyEventKind::Release
        } else {
            KeyEventKind::Press
        };
        let cp = if codepoint == 0 { None } else { Some(codepoint) };
        let input = KeyInput::simple(key, cp, shift, alt, ctrl, kind);
        self.inner
            .lock()
            .unwrap()
            .encode_key(&input, &server_os, win32_input_mode)
    }

    pub fn encode_pointer(
        &self,
        col: i32,
        row: i32,
        button: i32,
        pressed: bool,
        moving: bool,
    ) -> Option<Vec<u8>> {
        self.inner
            .lock()
            .unwrap()
            .encode_pointer(col, row, button, pressed, moving)
    }

    pub fn encode_wheel(&self, col: i32, row: i32, delta_lines: i32) -> Option<Vec<u8>> {
        self.inner
            .lock()
            .unwrap()
            .encode_wheel(col, row, delta_lines)
    }

    pub fn word_bounds_at(&self, col: u32, row: u32) -> Option<FfiColRange> {
        self.inner
            .lock()
            .unwrap()
            .word_bounds_at(col as usize, row as usize)
            .map(|(start, end)| FfiColRange { start, end })
    }

    pub fn line_bounds_at(&self, row: u32) -> Option<FfiColRange> {
        self.inner
            .lock()
            .unwrap()
            .line_bounds_at(row as usize)
            .map(|(start, end)| FfiColRange { start, end })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiMdAlign {
    None,
    Left,
    Center,
    Right,
}

impl From<MdAlign> for FfiMdAlign {
    fn from(align: MdAlign) -> Self {
        match align {
            MdAlign::None => Self::None,
            MdAlign::Left => Self::Left,
            MdAlign::Center => Self::Center,
            MdAlign::Right => Self::Right,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiMdLinkKind {
    None,
    External,
    LocalFile,
}

impl From<MdLinkKind> for FfiMdLinkKind {
    fn from(kind: MdLinkKind) -> Self {
        match kind {
            MdLinkKind::None => Self::None,
            MdLinkKind::External => Self::External,
            MdLinkKind::LocalFile => Self::LocalFile,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFileLinkTarget {
    pub raw_path: String,
    pub line_start: Option<u32>,
    pub line_end: Option<u32>,
}

impl From<FileLinkTarget> for FfiFileLinkTarget {
    fn from(target: FileLinkTarget) -> Self {
        Self {
            raw_path: target.raw_path,
            line_start: target.line_start,
            line_end: target.line_end,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiMdRun {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub code: bool,
    pub link: Option<String>,
    pub link_kind: FfiMdLinkKind,
}

impl From<MdRun> for FfiMdRun {
    fn from(run: MdRun) -> Self {
        Self {
            text: run.text,
            bold: run.bold,
            italic: run.italic,
            strikethrough: run.strikethrough,
            code: run.code,
            link: run.link,
            link_kind: run.link_kind.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiMdTableCell {
    pub runs: Vec<FfiMdRun>,
}

impl From<MdTableCell> for FfiMdTableCell {
    fn from(cell: MdTableCell) -> Self {
        Self {
            runs: cell.runs.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiMdListItem {
    pub checked: Option<bool>,
    pub children: Vec<u32>,
}

impl From<MdListItem> for FfiMdListItem {
    fn from(item: MdListItem) -> Self {
        Self {
            checked: item.checked,
            children: item.children,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiMdBlock {
    Heading {
        level: u8,
        runs: Vec<FfiMdRun>,
    },
    Paragraph {
        runs: Vec<FfiMdRun>,
    },
    Image {
        alt: String,
        src: String,
    },
    CodeBlock {
        lang: Option<String>,
        code: String,
    },
    BlockQuote {
        children: Vec<u32>,
    },
    ListBlock {
        ordered: bool,
        start: u64,
        items: Vec<FfiMdListItem>,
    },
    Table {
        alignments: Vec<FfiMdAlign>,
        headers: Vec<FfiMdTableCell>,
        rows: Vec<Vec<FfiMdTableCell>>,
    },
    ThematicBreak,
}

impl From<MdBlock> for FfiMdBlock {
    fn from(block: MdBlock) -> Self {
        match block {
            MdBlock::Heading { level, runs } => Self::Heading {
                level,
                runs: runs.into_iter().map(Into::into).collect(),
            },
            MdBlock::Paragraph { runs } => Self::Paragraph {
                runs: runs.into_iter().map(Into::into).collect(),
            },
            MdBlock::Image { alt, src } => Self::Image { alt, src },
            MdBlock::CodeBlock { lang, code } => Self::CodeBlock { lang, code },
            MdBlock::BlockQuote { children } => Self::BlockQuote { children },
            MdBlock::List {
                ordered,
                start,
                items,
            } => Self::ListBlock {
                ordered,
                start,
                items: items.into_iter().map(Into::into).collect(),
            },
            MdBlock::Table {
                alignments,
                headers,
                rows,
            } => Self::Table {
                alignments: alignments.into_iter().map(Into::into).collect(),
                headers: headers.into_iter().map(Into::into).collect(),
                rows: rows
                    .into_iter()
                    .map(|row| row.into_iter().map(Into::into).collect())
                    .collect(),
            },
            MdBlock::ThematicBreak => Self::ThematicBreak,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiMdDocument {
    pub blocks: Vec<FfiMdBlock>,
    pub root: Vec<u32>,
}

impl From<MdDocument> for FfiMdDocument {
    fn from(doc: MdDocument) -> Self {
        Self {
            blocks: doc.blocks.into_iter().map(Into::into).collect(),
            root: doc.root,
        }
    }
}

/// Parses CommonMark + GFM (tables, strikethrough, task lists) into an arena-indexed AST.
#[uniffi::export]
pub fn parse_markdown(text: String) -> FfiMdDocument {
    markdown::parse_markdown(&text).into()
}

/// Extracts an optional trailing 1-based line anchor (`#L42`, `#L10-L25`, `#L10-25`,
/// `:42`, `:42:8`, `:10-20`) from a local file link target.
#[uniffi::export]
pub fn parse_file_link_target(raw: String) -> FfiFileLinkTarget {
    markdown::parse_file_link_target(&raw).into()
}

/// Joins multi-line soft-wrapped terminal or TUI box path text into a single-line candidate.
#[uniffi::export]
pub fn join_soft_wrapped_path_input(raw: String) -> String {
    manual_path::join_soft_wrapped_path_input(&raw)
}

/// Normalizes manually pasted or selected path text into 0, 1, or 2 candidate targets.
#[uniffi::export]
pub fn normalize_manual_file_input(raw: String, server_os: String) -> Vec<FfiFileLinkTarget> {
    manual_path::normalize_manual_file_input(&raw, &server_os)
        .into_iter()
        .map(Into::into)
        .collect()
}

#[cfg(test)]
mod markdown_tests {
    use super::*;

    #[test]
    fn parses_heading_and_checked_task_list() {
        let doc: FfiMdDocument = crate::parse_markdown("# Hi\n\n- [x] **ok**".into());
        assert_eq!(doc.root.len(), 2);

        match &doc.blocks[doc.root[0] as usize] {
            FfiMdBlock::Heading { level, runs } => {
                assert_eq!(*level, 1);
                assert_eq!(runs.len(), 1);
                assert_eq!(runs[0].text, "Hi");
            }
            other => panic!("expected Heading, got {other:?}"),
        }

        match &doc.blocks[doc.root[1] as usize] {
            FfiMdBlock::ListBlock {
                ordered,
                start,
                items,
            } => {
                assert!(!ordered);
                assert_eq!(*start, 1);
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].checked, Some(true));
                assert_eq!(items[0].children.len(), 1);
                match &doc.blocks[items[0].children[0] as usize] {
                    FfiMdBlock::Paragraph { runs } => {
                        assert_eq!(runs.len(), 1);
                        assert_eq!(runs[0].text, "ok");
                        assert!(runs[0].bold);
                    }
                    other => panic!("expected Paragraph in list item, got {other:?}"),
                }
            }
            other => panic!("expected ListBlock, got {other:?}"),
        }
    }

    #[test]
    fn converts_all_block_and_inline_variants() {
        let md = "\
> quoted *em* ~~strike~~ `code` [link](https://example.com)

```rust
fn main() {}
```

---

| L | C | R | N |
| :--- | :---: | ---: | --- |
| a | b | c | d |
";
        let doc = crate::parse_markdown(md.into());
        assert_eq!(doc.root.len(), 4);

        match &doc.blocks[doc.root[0] as usize] {
            FfiMdBlock::BlockQuote { children } => {
                assert_eq!(children.len(), 1);
                match &doc.blocks[children[0] as usize] {
                    FfiMdBlock::Paragraph { runs } => {
                        assert!(runs.iter().any(|r| r.italic && r.text == "em"));
                        assert!(runs.iter().any(|r| r.strikethrough && r.text == "strike"));
                        assert!(runs.iter().any(|r| r.code && r.text == "code"));
                        assert!(runs
                            .iter()
                            .any(|r| r.text == "link"
                                && r.link.as_deref() == Some("https://example.com")
                                && r.link_kind == FfiMdLinkKind::External));
                    }
                    other => panic!("expected Paragraph inside BlockQuote, got {other:?}"),
                }
            }
            other => panic!("expected BlockQuote, got {other:?}"),
        }

        assert_eq!(
            doc.blocks[doc.root[1] as usize],
            FfiMdBlock::CodeBlock {
                lang: Some("rust".into()),
                code: "fn main() {}".into(),
            }
        );

        assert_eq!(doc.blocks[doc.root[2] as usize], FfiMdBlock::ThematicBreak);

        match &doc.blocks[doc.root[3] as usize] {
            FfiMdBlock::Table {
                alignments,
                headers,
                rows,
            } => {
                assert_eq!(
                    alignments,
                    &vec![
                        FfiMdAlign::Left,
                        FfiMdAlign::Center,
                        FfiMdAlign::Right,
                        FfiMdAlign::None,
                    ]
                );
                assert_eq!(headers.len(), 4);
                assert_eq!(headers[0].runs[0].text, "L");
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0][3].runs[0].text, "d");
            }
            other => panic!("expected Table, got {other:?}"),
        }
    }

    #[test]
    fn term_engine_exports_alt_screen_wheel_and_selection_bounds() {
        let engine = TermEngine::new(24, 5, 100);
        assert!(!engine.state().alt_screen);
        let st = engine.write("hi src/app.rs\x1b[?1000;1006h".as_bytes().to_vec());
        assert!(st.mouse_tracking);
        assert_eq!(
            engine.encode_wheel(1, 2, 1),
            Some(b"\x1b[<64;2;3M".to_vec())
        );
        assert_eq!(
            engine.word_bounds_at(5, 0),
            Some(FfiColRange { start: 3, end: 12 })
        );
        assert_eq!(
            engine.line_bounds_at(0),
            Some(FfiColRange { start: 0, end: 12 })
        );
        let st_alt = engine.write(b"\x1b[?1000l\x1b[?1049h".to_vec());
        assert!(st_alt.alt_screen);
        assert_eq!(engine.encode_wheel(0, 0, -2), Some(b"\x1b[B\x1b[B".to_vec()));
    }
}
