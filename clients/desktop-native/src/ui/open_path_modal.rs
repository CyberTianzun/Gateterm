//! Lightweight "Open File Path" input modal (`Ctrl+Shift+O` / `Cmd+Shift+O`):
//! normalizes soft-wrapped terminal paths / surrounding prose and pre-validates via
//! `GET /api/files/meta` (with at most 1 trailing-whitespace fallback on `404 not_found`)
//! before handing off to the existing `FileViewer`.

use gateterm_client_core::manual_path::{
    join_soft_wrapped_path_input, normalize_manual_file_input,
};
use gateterm_client_core::markdown::FileLinkTarget;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton,
    ParentElement as _, SharedString, Styled as _, div, px,
};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    v_flex,
};

use super::app::GatetermWorkbench;
use super::file_viewer_modal::FileViewerRequest;
use crate::client::api::{FileApiError, GateHttpClient};
use crate::i18n::Locale;

pub const MAX_TERMINAL_SELECTION_PREFILL_CHARS: usize = 2048;

#[derive(Debug, Clone, Default)]
pub struct OpenPathModalState {
    pub open: bool,
    pub server_id: String,
    pub base_cwd: Option<String>,
    pub server_os: String,
    pub submitting: bool,
    pub error: Option<String>,
    pub revision: u64,
}

impl OpenPathModalState {
    pub fn open_for(
        &mut self,
        server_id: String,
        server_os: String,
        base_cwd: Option<String>,
    ) -> u64 {
        self.revision = self.revision.wrapping_add(1);
        self.open = true;
        self.server_id = server_id;
        self.server_os = server_os;
        self.base_cwd = base_cwd
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.submitting = false;
        self.error = None;
        self.revision
    }

    pub fn close(&mut self) {
        self.open = false;
        self.submitting = false;
        self.error = None;
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn on_input_edited(&mut self) {
        self.error = None;
        if self.submitting {
            self.revision = self.revision.wrapping_add(1);
            self.submitting = false;
        }
    }

    pub fn begin_submit(&mut self) -> Option<u64> {
        if !self.open || self.submitting {
            return None;
        }
        self.revision = self.revision.wrapping_add(1);
        self.submitting = true;
        self.error = None;
        Some(self.revision)
    }

    pub fn is_active_revision(&self, rev: u64) -> bool {
        self.open && self.revision == rev
    }

    pub fn finish_submit_error(&mut self, rev: u64, message: String) -> bool {
        if !self.is_active_revision(rev) {
            return false;
        }
        self.submitting = false;
        self.error = Some(message);
        true
    }

    pub fn finish_submit_success(&mut self, rev: u64) -> bool {
        if !self.is_active_revision(rev) {
            return false;
        }
        self.close();
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ManualOpenError {
    #[error("invalid file path")]
    InvalidPath,
    #[error(transparent)]
    Api(#[from] FileApiError),
}

impl ManualOpenError {
    pub fn localized_message(&self, locale: Locale) -> String {
        match self {
            Self::InvalidPath => locale.open_path_invalid_path_message(),
            Self::Api(err) => locale.file_api_error_message(err),
        }
    }
}

pub fn prefill_from_terminal_selection(selection: Option<&str>) -> Option<String> {
    let raw = selection?;
    let char_count = raw.chars().count();
    if !(1..=MAX_TERMINAL_SELECTION_PREFILL_CHARS).contains(&char_count) {
        return None;
    }
    let joined = join_soft_wrapped_path_input(raw);
    (!joined.is_empty()).then_some(joined)
}

pub async fn resolve_manual_open_with<T, F, Fut>(
    raw_input: &str,
    server_os: &str,
    base_cwd: Option<&str>,
    mut meta_fn: F,
) -> Result<FileViewerRequest, ManualOpenError>
where
    F: FnMut(String, Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<T, FileApiError>>,
{
    let candidates = normalize_manual_file_input(raw_input, server_os);
    if candidates.is_empty() {
        return Err(ManualOpenError::InvalidPath);
    }

    let normalized_cwd = base_cwd
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let build_request = |target: &FileLinkTarget| FileViewerRequest {
        server_id: String::new(),
        raw_path: target.raw_path.clone(),
        base_cwd: normalized_cwd.clone(),
        base_file: None,
        line_start: target.line_start,
        line_end: target.line_end,
    };

    let primary = &candidates[0];
    match meta_fn(primary.raw_path.clone(), normalized_cwd.clone()).await {
        Ok(_) => Ok(build_request(primary)),
        Err(primary_err @ FileApiError::NotFound { .. }) if candidates.len() > 1 => {
            let fallback = &candidates[1];
            match meta_fn(fallback.raw_path.clone(), normalized_cwd.clone()).await {
                Ok(_) => Ok(build_request(fallback)),
                Err(FileApiError::NotFound { .. }) => Err(ManualOpenError::Api(primary_err)),
                Err(fallback_err) => Err(ManualOpenError::Api(fallback_err)),
            }
        }
        Err(err) => Err(ManualOpenError::Api(err)),
    }
}

pub async fn resolve_manual_open_request(
    http: &GateHttpClient,
    raw_input: &str,
    server_os: &str,
    base_cwd: Option<&str>,
) -> Result<FileViewerRequest, ManualOpenError> {
    resolve_manual_open_with(raw_input, server_os, base_cwd, |path, cwd| async move {
        http.fetch_file_meta(&path, cwd.as_deref(), None).await
    })
    .await
}

pub fn render_open_path_modal(
    workbench: &GatetermWorkbench,
    cx: &mut Context<GatetermWorkbench>,
) -> Option<AnyElement> {
    if !workbench.open_path_modal.open {
        return None;
    }

    let locale = workbench.locale;
    let state = &workbench.open_path_modal;
    let srv_id = if state.server_id.is_empty() {
        &workbench.active_server_id
    } else {
        &state.server_id
    };
    let server_name: SharedString = workbench
        .servers
        .get(srv_id)
        .map(|s| s.profile.name.clone())
        .unwrap_or_else(|| srv_id.clone())
        .into();
    let has_text = !workbench.open_path_input.read(cx).value().is_empty();
    let submitting = state.submitting;

    let dialog = v_flex()
        .id("open-path-modal-card")
        .occlude()
        .w(px(500.0))
        .rounded(px(8.0))
        .bg(cx.theme().background)
        .border_1()
        .border_color(cx.theme().border)
        .shadow_lg()
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            h_flex()
                .w_full()
                .h(px(44.0))
                .px_4()
                .items_center()
                .justify_between()
                .bg(cx.theme().tab_bar)
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(IconName::FolderOpen)
                                .small()
                                .text_color(cx.theme().primary),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(cx.theme().foreground)
                                .child(locale.open_path_title()),
                        )
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded(px(4.0))
                                .bg(cx.theme().secondary)
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(server_name),
                        ),
                )
                .child(
                    Button::new("open-path-close")
                        .xsmall()
                        .ghost()
                        .icon(IconName::Close)
                        .tooltip(locale.t("关闭 (Esc)", "Close (Esc)"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_open_path_modal(window, cx);
                        })),
                ),
        )
        .child(
            v_flex()
                .w_full()
                .p_4()
                .gap_2p5()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .font_family(SharedString::from(
                                    workbench.config.font_family.clone(),
                                ))
                                .capture_action(cx.listener(
                                    |this, _: &gpui_kit::component::input::Paste, window, cx| {
                                        this.handle_open_path_input_paste_action(window, cx);
                                    },
                                ))
                                .child(Input::new(&workbench.open_path_input).small()),
                        )
                        .children(has_text.then(|| {
                            Button::new("open-path-clear")
                                .small()
                                .ghost()
                                .label(locale.open_path_clear_label())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.clear_open_path_input(window, cx);
                                }))
                        }))
                        .child(
                            Button::new("open-path-paste")
                                .small()
                                .secondary()
                                .label(locale.open_path_paste_label())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.paste_into_open_path_input(window, cx);
                                })),
                        ),
                )
                .children(state.base_cwd.as_deref().map(|cwd| {
                    div()
                        .w_full()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(locale.open_path_base_cwd_hint(cwd)))
                }))
                .children(state.error.as_ref().map(|err| {
                    h_flex()
                        .w_full()
                        .px_2p5()
                        .py_2()
                        .gap_2()
                        .items_center()
                        .rounded(px(6.0))
                        .bg(cx.theme().danger.opacity(0.12))
                        .border_1()
                        .border_color(cx.theme().danger.opacity(0.35))
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .xsmall()
                                .text_color(cx.theme().danger),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_xs()
                                .text_color(cx.theme().danger)
                                .child(SharedString::from(err.clone())),
                        )
                }))
                .child(
                    h_flex()
                        .pt_1()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("open-path-cancel")
                                .small()
                                .ghost()
                                .label(locale.open_path_cancel_label())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_open_path_modal(window, cx);
                                })),
                        )
                        .child(
                            Button::new("open-path-submit")
                                .small()
                                .primary()
                                .loading(submitting)
                                .disabled(submitting)
                                .label(locale.open_path_open_label(submitting))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_open_path_modal(window, cx);
                                })),
                        ),
                ),
        );

    Some(
        div()
            .id("open-path-modal-backdrop")
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(gpui::black().opacity(0.55))
            .flex()
            .items_center()
            .justify_center()
            .on_action(cx.listener(
                |this, _: &gpui_kit::component::input::Escape, window, cx| {
                    this.close_open_path_modal(window, cx);
                },
            ))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let key = ev.keystroke.key.to_ascii_lowercase();
                let m = &ev.keystroke.modifiers;
                if key == "escape" && !m.control && !m.alt && !m.platform && !m.shift {
                    this.close_open_path_modal(window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.close_open_path_modal(window, cx);
                }),
            )
            .child(dialog)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::api::{FileKind, FileMetaResponse};
    use std::cell::RefCell;

    fn sample_meta(path: &str) -> FileMetaResponse {
        FileMetaResponse {
            path: path.to_string(),
            name: "report.html".to_string(),
            kind: FileKind::Html,
            mime: "text/html".to_string(),
            size: 512,
            modified_at: None,
            previewable: true,
            reason: None,
        }
    }

    #[test]
    fn prefill_from_terminal_selection_trims_and_joins_up_to_2048_chars() {
        assert_eq!(prefill_from_terminal_selection(None), None);
        assert_eq!(prefill_from_terminal_selection(Some("")), None);
        assert_eq!(prefill_from_terminal_selection(Some("   \r\n  ")), None);

        assert_eq!(
            prefill_from_terminal_selection(Some("  /tmp/out/report.html:42  ")),
            Some("/tmp/out/report.html:42".to_string())
        );

        let wrapped = "│ /Users/hiro/very/long/re │\r\n│ port.html                │";
        assert_eq!(
            prefill_from_terminal_selection(Some(wrapped)),
            Some("/Users/hiro/very/long/report.html".to_string())
        );

        let exact_limit = format!("/{}", "a".repeat(2047));
        assert_eq!(exact_limit.chars().count(), 2048);
        assert_eq!(
            prefill_from_terminal_selection(Some(&exact_limit)),
            Some(exact_limit)
        );

        let over_limit = format!("/{}", "a".repeat(2048));
        assert_eq!(over_limit.chars().count(), 2049);
        assert_eq!(prefill_from_terminal_selection(Some(&over_limit)), None);

        // Multi-byte UTF-8 counts characters (Unicode scalar values), not bytes
        let cjk_2048 = "文".repeat(2048);
        assert_eq!(
            prefill_from_terminal_selection(Some(&cjk_2048)),
            Some(cjk_2048)
        );
        let cjk_2049 = "文".repeat(2049);
        assert_eq!(prefill_from_terminal_selection(Some(&cjk_2049)), None);
    }

    #[tokio::test]
    async fn resolve_manual_open_rejects_empty_and_external_urls_without_meta_calls() {
        for bad in [
            "",
            "   ",
            "https://evil.com/report.html",
            "file://evil.com/share/a.txt",
            r"\\evil\share\a.txt",
        ] {
            let calls = RefCell::new(Vec::<(String, Option<String>)>::new());
            let res = resolve_manual_open_with(bad, "windows", Some(r"D:\repo"), |p, cwd| {
                calls.borrow_mut().push((p, cwd));
                async { Ok(sample_meta("/unused")) }
            })
            .await;
            assert_eq!(res, Err(ManualOpenError::InvalidPath), "input={bad:?}");
            assert!(
                calls.borrow().is_empty(),
                "expected 0 meta_fn calls for {bad:?}"
            );
        }
    }

    #[tokio::test]
    async fn resolve_manual_open_returns_primary_candidate_on_first_hit() {
        let calls = RefCell::new(Vec::<(String, Option<String>)>::new());
        let res = resolve_manual_open_with(
            "查看 `/tmp/report.html`:15-30。",
            "linux",
            Some("/workspace/app"),
            |path, cwd| {
                calls.borrow_mut().push((path.clone(), cwd));
                async move {
                    let mut meta = sample_meta(&path);
                    meta.previewable = false; // Even non-previewable files hand off to FileViewer
                    Ok(meta)
                }
            },
        )
        .await
        .expect("primary meta hit should resolve");

        assert_eq!(
            *calls.borrow(),
            vec![(
                "/tmp/report.html".to_string(),
                Some("/workspace/app".to_string())
            )]
        );
        assert_eq!(
            res,
            FileViewerRequest {
                server_id: String::new(),
                raw_path: "/tmp/report.html".to_string(),
                base_cwd: Some("/workspace/app".to_string()),
                base_file: None,
                line_start: Some(15),
                line_end: Some(30),
            }
        );
    }

    #[tokio::test]
    async fn resolve_manual_open_falls_back_once_on_not_found_for_trailing_prose() {
        let calls = RefCell::new(Vec::<(String, Option<String>)>::new());
        let res = resolve_manual_open_with(
            r"C:\Program Files\App\out.png (240KB)",
            "windows",
            None,
            |path, cwd| {
                calls.borrow_mut().push((path.clone(), cwd));
                async move {
                    if path == r"C:\Program Files\App\out.png (240KB)" {
                        Err(FileApiError::NotFound {
                            message: "not found".into(),
                        })
                    } else if path == r"C:\Program Files\App\out.png" {
                        Ok(sample_meta(&path))
                    } else {
                        panic!("unexpected path probed: {path}");
                    }
                }
            },
        )
        .await
        .expect("fallback candidate should succeed on primary 404");

        assert_eq!(
            *calls.borrow(),
            vec![
                (r"C:\Program Files\App\out.png (240KB)".to_string(), None),
                (r"C:\Program Files\App\out.png".to_string(), None),
            ]
        );
        assert_eq!(res.raw_path, r"C:\Program Files\App\out.png");
    }

    #[tokio::test]
    async fn resolve_manual_open_fallback_preserves_primary_not_found_or_surfaces_specific_error() {
        // Both primary and fallback NotFound -> keeps primary error
        let res_both_404 = resolve_manual_open_with(
            "/tmp/missing.html 已生成",
            "linux",
            None,
            |path, _cwd| async move {
                Err::<FileMetaResponse, _>(FileApiError::NotFound { message: path })
            },
        )
        .await;
        assert_eq!(
            res_both_404,
            Err(ManualOpenError::Api(FileApiError::NotFound {
                message: "/tmp/missing.html 已生成".into()
            }))
        );

        // Primary NotFound + fallback IsDirectory -> surfaces specific fallback error
        let res_dir = resolve_manual_open_with(
            "/tmp/mydir 已生成",
            "linux",
            None,
            |path, _cwd| async move {
                if path == "/tmp/mydir 已生成" {
                    Err::<FileMetaResponse, _>(FileApiError::NotFound {
                        message: "not found".into(),
                    })
                } else {
                    Err::<FileMetaResponse, _>(FileApiError::IsDirectory {
                        message: "is directory".into(),
                    })
                }
            },
        )
        .await;
        assert_eq!(
            res_dir,
            Err(ManualOpenError::Api(FileApiError::IsDirectory {
                message: "is directory".into()
            }))
        );
    }

    #[tokio::test]
    async fn resolve_manual_open_does_not_fallback_on_unsupported_or_forbidden_errors() {
        for fatal_err in [
            FileApiError::UnsupportedServer,
            FileApiError::OutsideAllowedRoots {
                message: "outside allowed roots".into(),
            },
            FileApiError::PermissionDenied {
                message: "permission denied".into(),
            },
            FileApiError::Disabled {
                message: "disabled".into(),
            },
            FileApiError::IsDirectory {
                message: "is directory".into(),
            },
        ] {
            let calls = RefCell::new(Vec::<String>::new());
            let err_to_return = fatal_err.clone();
            let res = resolve_manual_open_with(
                "/tmp/report.html 已生成完毕",
                "linux",
                None,
                |path, _cwd| {
                    calls.borrow_mut().push(path);
                    let e = err_to_return.clone();
                    async move { Err::<FileMetaResponse, _>(e) }
                },
            )
            .await;

            assert_eq!(res, Err(ManualOpenError::Api(fatal_err)));
            assert_eq!(
                *calls.borrow(),
                vec!["/tmp/report.html 已生成完毕".to_string()],
                "must stop after 1 call without invoking whitespace fallback"
            );
        }
    }

    #[test]
    fn modal_state_revision_guards_stale_requests_and_cancels_on_input_edit() {
        let mut st = OpenPathModalState::default();
        let open_rev = st.open_for(
            "local".into(),
            "windows".into(),
            Some(r"D:\online\Octoterm".into()),
        );
        assert!(st.open);
        assert_eq!(st.server_id, "local");
        assert_eq!(st.server_os, "windows");
        assert_eq!(st.base_cwd.as_deref(), Some(r"D:\online\Octoterm"));
        assert!(!st.submitting);
        assert!(st.error.is_none());

        let submit_rev = st.begin_submit().expect("should start submit");
        assert!(submit_rev > open_rev);
        assert!(st.submitting);
        assert!(st.is_active_revision(submit_rev));
        // Duplicate submit while already submitting is rejected
        assert_eq!(st.begin_submit(), None);

        // Editing input while submitting clears error, bumps revision, and unlocks submitting
        st.error = Some("stale".into());
        st.on_input_edited();
        assert!(st.error.is_none());
        assert!(!st.submitting);
        assert!(!st.is_active_revision(submit_rev));
        assert!(!st.finish_submit_error(submit_rev, "late error".into()));
        assert!(!st.finish_submit_success(submit_rev));
        assert!(st.open);

        // Fresh submit after edit succeeds and closes modal
        let submit_rev2 = st.begin_submit().expect("should allow fresh submit after edit");
        assert!(st.finish_submit_success(submit_rev2));
        assert!(!st.open);
        assert!(!st.submitting);
        assert!(!st.is_active_revision(submit_rev2));
    }

    #[test]
    fn manual_open_error_formats_localized_messages() {
        assert_eq!(
            ManualOpenError::InvalidPath.localized_message(Locale::ZhCn),
            "无效的文件路径。"
        );
        assert_eq!(
            ManualOpenError::InvalidPath.localized_message(Locale::En),
            "Invalid file path."
        );
        assert!(
            ManualOpenError::Api(FileApiError::NotFound {
                message: "nope".into()
            })
            .localized_message(Locale::En)
            .contains("File not found")
        );
    }

    #[tokio::test]
    async fn resolve_manual_open_request_end_to_end_over_http_client() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let mut request_lines = Vec::new();
            for idx in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                request_lines.push(req.lines().next().unwrap_or("").to_string());
                let (status, body) = if idx == 0 {
                    (
                        "404 Not Found",
                        r#"{"error":"not_found","message":"file does not exist"}"#,
                    )
                } else {
                    (
                        "200 OK",
                        r#"{"path":"/srv/docs/report.html","name":"report.html","kind":"html","mime":"text/html","size":128,"modified_at":null,"previewable":true,"reason":null}"#,
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
            request_lines
        });

        let http = GateHttpClient::new(format!("http://{addr}"), "test-token");
        let resolved =
            resolve_manual_open_request(&http, "docs/report.html:12 已生成", "linux", Some("/srv"))
                .await
                .expect("should fallback from primary 404 to whitespace-trimmed candidate");

        let req_lines = server.await.unwrap();
        assert_eq!(req_lines.len(), 2);
        assert!(req_lines[0].contains("cwd=%2Fsrv"));
        assert!(req_lines[1].contains("path=docs%2Freport.html"));
        assert_eq!(
            resolved,
            FileViewerRequest {
                server_id: String::new(),
                raw_path: "docs/report.html".to_string(),
                base_cwd: Some("/srv".to_string()),
                base_file: None,
                line_start: Some(12),
                line_end: None,
            }
        );
    }
}
