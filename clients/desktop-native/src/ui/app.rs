//! Main `GatetermWorkbench` GPUI view: manages embedded local server,
//! multi-server WebSocket/HTTP connections, integrated GPUI virtual `TitleBar`,
//! sidebar (servers, sessions, agent state badges), N-ary equal split-pane terminal
//! workbench, structured chat view, in-terminal scrollback search (`Ctrl+F`),
//! `clients/web`-style New Session popup menu, history browser, and settings modal.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

use gateterm_client_core::manual_path::join_soft_wrapped_path_input;
use gateterm_client_core::markdown::parse_file_link_target;
use gateterm_protocol::{
    AgentState, AttachMode, ClientMsg, ServerMsg, SessionEventKind, SessionInfo,
};
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, actions,
    div, px,
};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, TitleBar,
    button::{Button, ButtonVariant, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    resizable::{h_resizable, resizable_panel},
    scroll::ScrollableElement as _,
    v_flex,
};
use tokio::sync::mpsc;

use super::chat_view::render_chat_view;
use super::file_viewer_modal::{
    FileViewerBody, FileViewerModalState, FileViewerRequest, load_file_viewer_payload,
    render_file_viewer_modal,
};
use super::history_modal::{HistoryModalState, render_history_modal};
use super::icons::GatetermIcon;
use super::lifecycle_modals::{
    HooksOnboardingModalState, OnboardingDecision, QuitConfirmModalState,
    decide_hooks_onboarding, render_hooks_onboarding_modal, render_quit_confirm_modal,
};
use super::markdown::{InlineImageCache, InlineImageKey, decode_render_image};
use super::new_session_modal::{NewSessionModalState, filtered_launchers, render_new_session_modal};
use super::open_path_modal::{
    OpenPathModalState, prefill_from_terminal_selection, render_open_path_modal,
    resolve_manual_open_request,
};
use super::pane::{SplitAxis, TabViewMode, WorkspaceTab};
use super::pending_banner::render_pending_banners;
use super::server_dialog::{ServerDialogState, render_server_dialog};
use super::settings_modal::{SettingsModalState, render_settings_modal};
use super::update_modal::{
    DEFAULT_RELEASES_URL, StagedAction, UpdateModalPhase, UpdateModalState,
    format_download_error, render_update_modal,
};
use crate::client::api::{
    AgentSessionInfo, ChatWindow, FileApiError, GateHttpClient, LauncherItem, PendingRequestInfo,
};
use crate::client::ws::{WsCommand, WsConnectionState, WsEvent, spawn_ws_worker};
use crate::client::{
    AgentDetailText, AgentNoticeKind, ChatTranscriptState, MAX_AUTO_OLDER_PAGES, OlderPageStep,
    apply_agent_event, apply_chat_window, apply_older_page, best_agent_for_session,
    chat_agent_for_session, classify_agent_detail, display_progress, has_user_prompt,
    is_unread_done, next_agent_refresh_backoff_ms, replace_all_agents,
    should_apply_agent_snapshot, should_refresh_agents_on_event,
};
use crate::config::{DesktopClientConfig, LOCAL_SERVER_ID, ServerProfile, parse_access_url};
use crate::gpui_tokio::Tokio;
use crate::i18n::{LanguagePref, Locale};
use crate::local_server::LocalServerSupervisor;
use crate::terminal::view::TerminalView;
use crate::theme::{TerminalPalette, TerminalPaletteId, apply_palette};

actions!(
    gateterm_desktop,
    [
        NewShellSession,
        OpenNewSessionMenu,
        ToggleSidebar,
        ToggleTerminalSearch,
        SplitHorizontal,
        SplitVertical,
        ToggleZoomPane,
        FocusNextPane,
        ToggleChatView,
        OpenHistoryModal,
        OpenPathModal,
        OpenSettingsModal,
        CloseActivePane,
    ]
);

pub struct ServerConnection {
    pub profile: ServerProfile,
    pub state: WsConnectionState,
    pub server_os: String,
    pub win32_input_mode: bool,
    pub cloud_server_id: Option<String>,
    pub cmd_tx: Option<mpsc::UnboundedSender<WsCommand>>,
    pub http: Option<GateHttpClient>,
    pub sessions: Vec<SessionInfo>,
    pub launchers: Vec<LauncherItem>,
    pub agent_sessions: HashMap<String, AgentSessionInfo>,
    pub unhydrated_agent_keys: HashSet<String>,
    pub agent_revision: u64,
    pub agent_refresh_epoch: u64,
    pub agent_refresh_in_flight: bool,
    pub agent_refresh_again: bool,
    pub agent_refresh_mismatch_retries: u8,
    pub agent_refresh_last_exhausted_at: Option<Instant>,
    pub transcript_enabled: bool,
    pub pending_requests: Vec<PendingRequestInfo>,
    pub chat_states: HashMap<u64, ChatTranscriptState>,
    pub auto_created_initial: bool,
    pub _worker_task: Option<Task<()>>,
}

impl ServerConnection {
    pub fn new(profile: ServerProfile) -> Self {
        Self {
            profile,
            state: WsConnectionState::Disconnected,
            server_os: String::new(),
            win32_input_mode: false,
            cloud_server_id: None,
            cmd_tx: None,
            http: None,
            sessions: Vec::new(),
            launchers: Vec::new(),
            agent_sessions: HashMap::new(),
            unhydrated_agent_keys: HashSet::new(),
            agent_revision: 0,
            agent_refresh_epoch: 0,
            agent_refresh_in_flight: false,
            agent_refresh_again: false,
            agent_refresh_mismatch_retries: 0,
            agent_refresh_last_exhausted_at: None,
            transcript_enabled: true,
            pending_requests: Vec::new(),
            chat_states: HashMap::new(),
            auto_created_initial: false,
            _worker_task: None,
        }
    }

    pub fn send_client_msg(&self, msg: ClientMsg) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(WsCommand::Control(msg));
        }
    }

    pub fn reset_agent_refresh_state(&mut self) {
        self.agent_refresh_epoch = self.agent_refresh_epoch.wrapping_add(1);
        self.agent_refresh_in_flight = false;
        self.agent_refresh_again = false;
        self.agent_refresh_mismatch_retries = 0;
        self.agent_refresh_last_exhausted_at = None;
        self.unhydrated_agent_keys.clear();
    }
}

pub struct GatetermWorkbench {
    pub focus_handle: FocusHandle,
    pub config: DesktopClientConfig,
    pub locale: Locale,
    pub servers: BTreeMap<String, ServerConnection>,
    pub active_server_id: String,
    pub local_supervisor: Option<LocalServerSupervisor>,

    pub tabs: Vec<WorkspaceTab>,
    pub active_tab_idx: usize,
    pub next_tab_id: u64,
    pub next_channel_id: u32,
    /// Map `(server_id, channel) -> Entity<TerminalView>`
    pub channel_views: HashMap<(String, u32), Entity<TerminalView>>,
    /// Pending split axis when a `NewSession` request is in-flight for `server_id`
    pub pending_create_split: HashMap<String, Option<SplitAxis>>,

    pub dismissed_pending: HashSet<String>,
    pub sidebar_collapsed: bool,
    pub terminal_search_open: bool,
    pub renaming_session: Option<(String, u64)>,

    pub new_session_modal: NewSessionModalState,
    pub history_modal: HistoryModalState,
    pub server_dialog: ServerDialogState,
    pub settings_modal: SettingsModalState,
    pub update_modal: UpdateModalState,
    pub open_path_modal: OpenPathModalState,
    pub file_viewer_modal: FileViewerModalState,
    pub hooks_onboarding_modal: HooksOnboardingModalState,
    pub quit_confirm_modal: QuitConfirmModalState,
    pub inline_image_cache: RefCell<InlineImageCache>,
    pub update_download_cancel: Option<tokio::sync::watch::Sender<bool>>,
    pub update_daily_task: Option<tokio::task::JoinHandle<()>>,

    pub new_session_filter_input: Entity<InputState>,
    pub terminal_search_input: Entity<InputState>,
    pub rename_input: Entity<InputState>,
    pub chat_prompt_input: Entity<InputState>,
    pub history_search_input: Entity<InputState>,
    pub open_path_input: Entity<InputState>,
    pub server_name_input: Entity<InputState>,
    pub server_url_input: Entity<InputState>,
    pub server_token_input: Entity<InputState>,
    pub font_family_input: Entity<InputState>,
    pub embedded_web_title_input: Entity<InputState>,
    pub embedded_listen_input: Entity<InputState>,
    pub embedded_token_input: Entity<InputState>,
    pub cloud_password_input: Entity<InputState>,
    pub cloud_code_input: Entity<InputState>,
    pub mcp_server_name_input: Entity<InputState>,

    pub system_tray: Option<crate::system::tray::SystemTray>,
    pub quitting: bool,
    pub window_hidden_to_tray: bool,
    pub initial_embedded_boot_done: bool,
    pub restored_local_session_ids: Vec<u64>,
    pub last_viewport_size: (u16, u16),
    pub last_remembered_session: Option<(String, u64)>,
    pub pending_focus_terminal: bool,
    pub last_window_title: String,
    pub cloud_abort: Option<tokio::task::AbortHandle>,
    pub cloud_generation: u64,
    pub mcp_status_generation: u64,

    _subscriptions: Vec<Subscription>,
}

impl Focusable for GatetermWorkbench {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl GatetermWorkbench {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let config = DesktopClientConfig::load();
        let locale = config.language.resolve();
        apply_palette(config.palette, cx);
        window.set_window_title("Gateterm");

        let new_session_filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(locale.t("筛选终端或 Agent 启动项…", "Filter shells & agent launchers..."))
        });
        let terminal_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(locale.t("搜索终端输出 (Enter 下一个)…", "Find in terminal (Enter next)..."))
        });
        let rename_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.t("新会话名称", "New session name"))
        });
        let chat_prompt_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.t(
                "向此终端会话发送指令 (按回车发送)…",
                "Send prompt to this terminal session (press Enter)...",
            ))
        });
        let history_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.t(
                "按标题、目录或模型搜索历史会话…",
                "Search history by title, directory, or model...",
            ))
        });
        let open_path_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.open_path_placeholder(""))
        });
        let server_name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(locale.t("例如：开发机 / GPU 节点", "e.g. Devbox / GPU Node"))
        });
        let server_url_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("http://127.0.0.1:7683/#token=...")
        });
        let server_token_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(
                locale.t(
                    "留空则自动从链接解析",
                    "Leave blank if URL includes #token=...",
                ),
            )
        });
        let font_family_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(config.font_family.clone())
                .placeholder("Cascadia Mono")
        });
        let embedded_listen_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(config.embedded_listen.clone())
                .placeholder("127.0.0.1:17683")
        });
        let embedded_token_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(config.embedded_token.clone())
                .placeholder(locale.t(
                    "至少 6 个字符或点击随机生成",
                    "At least 6 characters or click Regenerate",
                ))
        });
        let cloud_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(locale.t("云账号密码", "Cloud account password"))
        });
        let cloud_code_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.t("6 位邮箱验证码", "6-digit email code"))
        });
        let mcp_server_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.t(
                "留空使用下方默认建议名",
                "Leave blank for suggested default below",
            ))
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(
            &mcp_server_name_input,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.settings_modal.mcp_copied_key = None;
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &chat_prompt_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    if let Some(tab) = this.tabs.get(this.active_tab_idx) {
                        let (srv_id, sid) = tab.active_session_key(cx);
                        this.send_chat_prompt_to_session(&srv_id, sid, window, cx);
                    }
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &rename_input,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.commit_rename_session(cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &history_search_input,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.refresh_history_list(false, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &open_path_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.open_path_modal.on_input_edited();
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.submit_open_path_modal(window, cx);
                }
                _ => {}
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &new_session_filter_input,
            window,
            |this, _, event: &InputEvent, _, cx| {
                match event {
                    InputEvent::Change => {
                        this.new_session_modal.selected_index = 0;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        this.launch_selected_from_new_session_modal(cx);
                    }
                    _ => {}
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &terminal_search_input,
            window,
            |this, input, event: &InputEvent, _, cx| {
                match event {
                    InputEvent::Change => {
                        let q = input.read(cx).value().to_string();
                        if let Some(tab) = this.tabs.get(this.active_tab_idx) {
                            let view = tab.active_terminal.clone();
                            view.update(cx, |v, cx| v.update_search_query(&q, cx));
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { secondary, shift } => {
                        let forward = !(*secondary || *shift);
                        if let Some(tab) = this.tabs.get(this.active_tab_idx) {
                            let view = tab.active_terminal.clone();
                            view.update(cx, |v, cx| v.step_search_match(forward, cx));
                        }
                        cx.notify();
                    }
                    _ => {}
                }
            },
        ));

        let mut servers = BTreeMap::new();
        for profile in &config.servers {
            servers.insert(profile.id.clone(), ServerConnection::new(profile.clone()));
        }
        let active_server_id = if servers.contains_key(LOCAL_SERVER_ID) {
            LOCAL_SERVER_ID.to_string()
        } else {
            servers
                .keys()
                .next()
                .cloned()
                .unwrap_or_else(|| LOCAL_SERVER_ID.to_string())
        };

        let mut settings_modal = SettingsModalState::default();
        settings_modal.autostart_enabled = crate::system::autostart::is_enabled().unwrap_or(false);
        settings_modal.server_summary = crate::system::configfile::load_server_summary();
        settings_modal.local_cloud_account = crate::system::cloud::status_from_local_creds();
        settings_modal.cloud_region = match &settings_modal.local_cloud_account {
            crate::system::cloud::CloudAccountStatus::LoggedIn { url, .. } => {
                crate::system::cloud::RelayRegion::from_url(url)
            }
            crate::system::cloud::CloudAccountStatus::LoggedOut => {
                crate::system::cloud::RelayRegion::China
            }
        };
        let init_listen = config
            .embedded_listen
            .trim()
            .parse::<std::net::SocketAddr>()
            .ok();
        settings_modal.pairing = crate::system::pairing::PairingState::new(
            init_listen,
            Some(config.embedded_token.as_str()),
            settings_modal.server_summary.web_title.as_deref(),
        );
        let embedded_web_title_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(
                    settings_modal
                        .server_summary
                        .web_title
                        .clone()
                        .unwrap_or_default(),
                )
                .placeholder(locale.t(
                    "例如：主力工作站 / Mac Studio（留空默认 gateterm）",
                    "e.g. Main Workstation / Mac Studio (blank for gateterm)",
                ))
        });

        let (tray_tx, mut tray_rx) = mpsc::unbounded_channel();
        let system_tray = match crate::system::tray::SystemTray::new(tray_tx, locale) {
            Ok(tray) => Some(tray),
            Err(err) => {
                tracing::warn!("Failed to initialize system tray icon: {err:#}");
                None
            }
        };

        let weak_this = cx.weak_entity();
        window
            .spawn(cx, async move |window_cx| {
                while let Some(action) = tray_rx.recv().await {
                    let Some(this) = weak_this.upgrade() else {
                        break;
                    };
                    let _ = window_cx.update(|window, cx| {
                        this.update(cx, |this, cx| {
                            this.handle_tray_action(action, window, cx);
                        });
                    });
                }
            })
            .detach();

        let weak_for_close = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            let Some(entity) = weak_for_close.upgrade() else {
                return true;
            };
            enum CloseDecision {
                HideToTray,
                PromptQuit(usize),
                QuitNow,
            }
            let decision = {
                let wb = entity.read(cx);
                if !wb.quitting && wb.config.close_to_tray && wb.system_tray.is_some() {
                    CloseDecision::HideToTray
                } else if !wb.quitting {
                    let active = wb.active_local_session_count();
                    if active > 0 {
                        CloseDecision::PromptQuit(active)
                    } else {
                        CloseDecision::QuitNow
                    }
                } else {
                    CloseDecision::QuitNow
                }
            };
            match decision {
                CloseDecision::HideToTray => {
                    entity.update(cx, |wb, cx| {
                        wb.open_path_modal.close();
                        wb.file_viewer_modal.hide_and_drop_webview(cx);
                        wb.file_viewer_modal.close();
                        wb.window_hidden_to_tray = true;
                        wb.detach_all_tabs(cx);
                    });
                    crate::system::window_ext::hide_window_to_tray(window, cx);
                    false
                }
                CloseDecision::PromptQuit(active) => {
                    let fh = entity.read(cx).focus_handle.clone();
                    entity.update(cx, |wb, cx| {
                        wb.open_path_modal.close();
                        wb.file_viewer_modal.hide_and_drop_webview(cx);
                        wb.file_viewer_modal.close();
                        wb.pending_focus_terminal = false;
                        wb.quit_confirm_modal.active_sessions = active;
                        wb.quit_confirm_modal.open = true;
                        cx.notify();
                    });
                    window.focus(&fh, cx);
                    false
                }
                CloseDecision::QuitNow => {
                    entity.update(cx, |wb, cx| {
                        if !wb.quitting
                            && let Some(snap_path) = crate::local_server::default_snapshot_path()
                        {
                            gateterm_server::session::persist::clear_snapshot(&snap_path);
                        }
                        wb.quitting = true;
                        wb.open_path_modal.close();
                        wb.file_viewer_modal.hide_and_drop_webview(cx);
                        wb.file_viewer_modal.close();
                        wb.cancel_active_update_download();
                        if let Some(daily) = wb.update_daily_task.take() {
                            daily.abort();
                        }
                        wb.shutdown_all_connections(cx);
                    });
                    true
                }
            }
        });

        let mut workbench = Self {
            focus_handle: cx.focus_handle(),
            config,
            locale,
            servers,
            active_server_id,
            local_supervisor: None,
            tabs: Vec::new(),
            active_tab_idx: 0,
            next_tab_id: 1,
            next_channel_id: 1,
            channel_views: HashMap::new(),
            pending_create_split: HashMap::new(),
            dismissed_pending: HashSet::new(),
            sidebar_collapsed: false,
            terminal_search_open: false,
            renaming_session: None,
            new_session_modal: NewSessionModalState::default(),
            history_modal: HistoryModalState::default(),
            server_dialog: ServerDialogState::default(),
            settings_modal,
            update_modal: UpdateModalState::default(),
            open_path_modal: OpenPathModalState::default(),
            file_viewer_modal: FileViewerModalState::default().with_focus_handle(cx.focus_handle()),
            hooks_onboarding_modal: HooksOnboardingModalState::default(),
            quit_confirm_modal: QuitConfirmModalState::default(),
            inline_image_cache: RefCell::new(InlineImageCache::default()),
            update_download_cancel: None,
            update_daily_task: None,
            new_session_filter_input,
            terminal_search_input,
            rename_input,
            chat_prompt_input,
            history_search_input,
            open_path_input,
            server_name_input,
            server_url_input,
            server_token_input,
            font_family_input,
            embedded_web_title_input,
            embedded_listen_input,
            embedded_token_input,
            cloud_password_input,
            cloud_code_input,
            mcp_server_name_input,
            system_tray,
            quitting: false,
            window_hidden_to_tray: false,
            initial_embedded_boot_done: false,
            restored_local_session_ids: Vec::new(),
            last_viewport_size: (100, 30),
            last_remembered_session: None,
            pending_focus_terminal: true,
            last_window_title: "Gateterm".to_string(),
            cloud_abort: None,
            cloud_generation: 0,
            mcp_status_generation: 0,
            _subscriptions: subscriptions,
        };

        workbench.initialize_connections(cx);
        workbench.start_update_daily_checks(cx);
        workbench
    }

    fn sync_server_update_status(outcome: &gateterm_updater::CheckOutcome) {
        let release_update = match outcome {
            gateterm_updater::CheckOutcome::UpdateAvailable { update, .. } => {
                Some(gateterm_server::update::ReleaseUpdate {
                    version: update.version.clone(),
                    url: update.release_url.clone(),
                })
            }
            gateterm_updater::CheckOutcome::UpToDate { .. } => None,
        };
        gateterm_server::update::record_external_status(env!("CARGO_PKG_VERSION"), release_update);
    }

    fn start_update_daily_checks(&mut self, cx: &mut Context<Self>) {
        let cfg = match gateterm_updater::CheckConfig::for_app(
            gateterm_updater::AppKind::DesktopNative,
            env!("CARGO_PKG_VERSION"),
        ) {
            Ok(cfg) => cfg,
            Err(err) => {
                tracing::warn!(error = %format!("{err:#}"), "Failed to build updater config");
                return;
            }
        };

        let (tx, mut rx) =
            mpsc::unbounded_channel::<(bool, Result<gateterm_updater::CheckOutcome, String>)>();
        let handle = Tokio::handle(cx);
        let _guard = handle.enter();
        self.update_daily_task = Some(gateterm_updater::start_daily_checks(
            cfg,
            move |is_startup, result| {
                if let Err(err) = &result {
                    tracing::debug!(error = %format!("{err:#}"), is_startup, "Background update check failed");
                }
                let _ = tx.send((is_startup, result.map_err(|e| format!("{e:#}"))));
            },
        ));

        cx.spawn(async move |this, cx| {
            while let Some((is_startup, result)) = rx.recv().await {
                let Ok(()) = this.update(cx, |this, cx| {
                    if let Ok(outcome) = &result {
                        Self::sync_server_update_status(outcome);
                    }
                    this.update_modal.apply_check_result(
                        0,
                        false,
                        is_startup,
                        this.window_hidden_to_tray,
                        this.locale,
                        result,
                    );
                    cx.notify();
                }) else {
                    break;
                };
            }
        })
        .detach();
    }

    pub fn surface_rollback_notice(&mut self, err_msg: String, cx: &mut Context<Self>) {
        if self.update_modal.is_downloading_or_preparing() {
            return;
        }
        let message = match self.locale {
            Locale::ZhCn => format!("上次应用更新未能完成，已自动恢复为当前版本。\n\n{err_msg}"),
            Locale::En => format!(
                "The previous update could not be applied and was rolled back to this version.\n\n{err_msg}"
            ),
        };
        let fallback_url = self
            .update_modal
            .update
            .as_ref()
            .map(|u| u.release_url.clone())
            .or_else(|| Some(DEFAULT_RELEASES_URL.to_owned()));
        self.update_modal.set_error(message, fallback_url);
        if self.window_hidden_to_tray {
            self.update_modal.pending_on_show = true;
        } else {
            self.update_modal.open = true;
        }
        cx.notify();
    }

    fn cancel_active_update_download(&mut self) {
        if let Some(tx) = self.update_download_cancel.take() {
            let _ = tx.send(true);
        }
    }

    pub fn trigger_manual_update_check(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        let Some(generation) = self.update_modal.begin_manual_check() else {
            cx.notify();
            return;
        };
        cx.notify();

        let cfg = match gateterm_updater::CheckConfig::for_app(
            gateterm_updater::AppKind::DesktopNative,
            env!("CARGO_PKG_VERSION"),
        ) {
            Ok(cfg) => cfg,
            Err(err) => {
                self.update_modal.apply_check_result(
                    generation,
                    true,
                    false,
                    self.window_hidden_to_tray,
                    self.locale,
                    Err(format!("{err:#}")),
                );
                cx.notify();
                return;
            }
        };

        let task = Tokio::spawn_result(cx, async move {
            Ok(gateterm_updater::check_now(&cfg, true)
                .await
                .map_err(|e| format!("{e:#}")))
        });

        cx.spawn(async move |this, cx| {
            let result = match task.await {
                Ok(res) => res,
                Err(err) => Err(format!("{err:#}")),
            };
            let _ = this.update(cx, |this, cx| {
                if let Ok(outcome) = &result {
                    Self::sync_server_update_status(outcome);
                }
                this.update_modal.apply_check_result(
                    generation,
                    true,
                    false,
                    this.window_hidden_to_tray,
                    this.locale,
                    result,
                );
                cx.notify();
            });
        })
        .detach();
    }

    pub fn start_update_download_and_apply(&mut self, cx: &mut Context<Self>) {
        if self.quitting || self.update_download_cancel.is_some() {
            return;
        }
        let Some(update) = self.update_modal.update.clone() else {
            return;
        };
        if !update.can_self_apply {
            self.open_update_release_page(update.release_url, cx);
            return;
        }
        let Some(artifact) = update.artifact.clone() else {
            return;
        };
        let Some(generation) = self.update_modal.begin_download(artifact.size) else {
            return;
        };
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        self.update_download_cancel = Some(cancel_tx);
        cx.notify();

        let (prog_tx, mut prog_rx) =
            mpsc::unbounded_channel::<gateterm_updater::DownloadProgress>();
        cx.spawn(async move |this, cx| {
            while let Some(progress) = prog_rx.recv().await {
                let Ok(()) = this.update(cx, |this, cx| {
                    if this
                        .update_modal
                        .apply_download_progress(generation, progress)
                    {
                        cx.notify();
                    }
                }) else {
                    break;
                };
            }
        })
        .detach();

        let locale = self.locale;
        let version = update.version.clone();
        let task = Tokio::spawn_result(cx, async move {
            let preflight = tokio::task::spawn_blocking(
                move || -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
                    let current_exe = std::env::current_exe().map_err(|e| match locale {
                        Locale::ZhCn => format!("无法定位当前可执行文件路径：{e}"),
                        Locale::En => format!("Could not locate current executable path: {e}"),
                    })?;
                    let canonical_target = gateterm_updater::preflight_writable(&current_exe)
                        .map_err(|e| format_download_error(locale, &e))?;
                    let cache_root = gateterm_updater::updates_cache_dir().map_err(|e| match locale {
                        Locale::ZhCn => format!("无法定位更新缓存目录：{e:#}"),
                        Locale::En => format!("Could not locate update cache directory: {e:#}"),
                    })?;
                    Ok((canonical_target, cache_root))
                },
            )
            .await
            .map_err(|e| anyhow::anyhow!("Update preflight task panicked: {e}"))?;

            let (canonical_target, cache_root) = match preflight {
                Ok(paths) => paths,
                Err(msg) => return Ok(Err(msg)),
            };

            let client = match gateterm_updater::build_download_http_client(
                env!("CARGO_PKG_VERSION"),
                false,
            ) {
                Ok(c) => c,
                Err(e) => {
                    return Ok(Err(match locale {
                        Locale::ZhCn => format!("无法初始化下载客户端：{e:#}"),
                        Locale::En => format!("Could not initialize HTTP client: {e:#}"),
                    }));
                }
            };

            let last_sent = std::sync::atomic::AtomicU64::new(0);
            let staged_res = gateterm_updater::download_and_stage(
                &client,
                gateterm_updater::AppKind::DesktopNative,
                &version,
                &artifact,
                &cache_root,
                cancel_rx,
                move |progress| {
                    let prev = last_sent.load(std::sync::atomic::Ordering::Relaxed);
                    if progress.downloaded == 0
                        || progress.downloaded >= progress.total
                        || progress.downloaded.saturating_sub(prev) >= 64 * 1024
                    {
                        last_sent.store(progress.downloaded, std::sync::atomic::Ordering::Relaxed);
                        let _ = prog_tx.send(progress);
                    }
                },
            )
            .await;

            let staged = match staged_res {
                Ok(s) => s,
                Err(err) => return Ok(Err(format_download_error(locale, &err))),
            };

            let target_check = canonical_target.clone();
            let post_preflight = tokio::task::spawn_blocking(move || {
                gateterm_updater::preflight_writable(&target_check)
                    .map_err(|e| format_download_error(locale, &e))
            })
            .await
            .map_err(|e| anyhow::anyhow!("Update post-preflight task panicked: {e}"))?;

            if let Err(msg) = post_preflight {
                let staging_dir = staged.staging_dir.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = std::fs::remove_dir_all(&staging_dir);
                })
                .await;
                return Ok(Err(msg));
            }

            Ok(Ok((staged, canonical_target, cache_root)))
        });

        cx.spawn(async move |this, cx| {
            let result = match task.await {
                Ok(res) => res,
                Err(err) => Err(format!("{err:#}")),
            };
            let _ = this.update(cx, |this, cx| {
                if generation != this.update_modal.download_generation || !this.update_modal.open {
                    if let Ok((staged, _, _)) = result {
                        std::thread::spawn(move || {
                            let _ = std::fs::remove_dir_all(&staged.staging_dir);
                        });
                    }
                    return;
                }
                this.update_download_cancel = None;
                match this.update_modal.apply_staged_result(generation, result) {
                    StagedAction::Ignored => {}
                    StagedAction::Failed => {
                        cx.notify();
                    }
                    StagedAction::ReadyToApply((staged, canonical_target, cache_root)) => {
                        this.quitting = true;
                        if let Some(daily) = this.update_daily_task.take() {
                            daily.abort();
                        }
                        if let Some(sup) = &this.local_supervisor
                            && sup.session_count() > 0
                            && let Some(snap_path) = crate::local_server::default_snapshot_path()
                        {
                            if let Err(err) = sup.save_sessions_snapshot(&snap_path) {
                                tracing::warn!(
                                    error = %format!("{err:#}"),
                                    "Failed to save sessions snapshot before self-update restart"
                                );
                            }
                        }
                        this.shutdown_all_connections(cx);
                        match gateterm_updater::spawn_apply_helper(
                            &staged,
                            &canonical_target,
                            &cache_root,
                        ) {
                            Ok(()) => {
                                this.update_modal.open = false;
                                cx.quit();
                            }
                            Err(err) => {
                                let reason = format!("{err:#}");
                                tracing::error!(error = %reason, "Failed to spawn self-update apply helper");
                                let staging_dir = staged.staging_dir;
                                std::thread::spawn(move || {
                                    let _ = std::fs::remove_dir_all(&staging_dir);
                                });
                                let message = match this.locale {
                                    Locale::ZhCn => format!(
                                        "本地服务已停止，但无法启动更新程序。\n\n{reason}\n\n请前往 GitHub Release 页面手动下载安装，或关闭后重新启动 Gateterm。"
                                    ),
                                    Locale::En => format!(
                                        "Local services were stopped, but the updater helper could not be started.\n\n{reason}\n\nPlease download the release from GitHub or close and restart Gateterm."
                                    ),
                                };
                                let fallback_url = this
                                    .update_modal
                                    .update
                                    .as_ref()
                                    .map(|u| u.release_url.clone())
                                    .or_else(|| Some(DEFAULT_RELEASES_URL.to_owned()));
                                this.update_modal.set_error(message, fallback_url);
                                this.update_modal.open = true;
                                cx.notify();
                            }
                        }
                    }
                }
            });
        })
        .detach();
    }

    pub fn skip_current_update_version(&mut self, version: String, cx: &mut Context<Self>) {
        Tokio::spawn(cx, async move {
            let _ = tokio::task::spawn_blocking(move || {
                if let Ok(path) = gateterm_updater::UpdateState::default_path(
                    gateterm_updater::AppKind::DesktopNative,
                ) {
                    let mut state = gateterm_updater::UpdateState::load(&path);
                    state.skipped_version = Some(version);
                    if let Err(err) = state.save(&path) {
                        tracing::warn!(error = %format!("{err:#}"), "Failed to persist skipped update version");
                    }
                }
            })
            .await;
        })
        .detach();
        self.cancel_or_close_update_modal(cx);
    }

    pub fn open_update_release_page(&mut self, url: String, cx: &mut Context<Self>) {
        match open::that_detached(&url) {
            Ok(()) => {
                if !self.quitting {
                    self.cancel_or_close_update_modal(cx);
                }
            }
            Err(err) => {
                let message = match self.locale {
                    Locale::ZhCn => format!("无法打开下载页面，请手动在浏览器访问：\n\n{url}\n\n{err}"),
                    Locale::En => format!(
                        "Could not open download page. Please open this URL in your browser:\n\n{url}\n\n{err}"
                    ),
                };
                self.update_modal.set_error(message, Some(url));
                cx.notify();
            }
        }
    }

    pub fn cancel_or_close_update_modal(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            cx.quit();
            return;
        }
        if matches!(self.update_modal.phase, UpdateModalPhase::Preparing) {
            return;
        }
        self.cancel_active_update_download();
        self.update_modal.cancel();
        self.pending_focus_terminal = true;
        cx.notify();
    }

    fn initialize_connections(&mut self, cx: &mut Context<Self>) {
        if self.config.start_embedded_server {
            self.start_embedded_server_async(cx);
        }

        let remote_ids: Vec<String> = self
            .servers
            .values()
            .filter(|s| !s.profile.is_embedded && s.profile.auto_connect)
            .map(|s| s.profile.id.clone())
            .collect();

        for id in remote_ids {
            self.connect_server(&id, cx);
        }
    }

    fn handle_tray_action(
        &mut self,
        action: crate::system::tray::TrayAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::system::tray::TrayAction;
        match action {
            TrayAction::ShowWindow => {
                crate::system::window_ext::show_and_focus_window(window, cx);
                self.restore_session_after_show(cx);
                if self.update_modal.on_show_window() {
                    cx.notify();
                }
            }
            TrayAction::OpenWeb => {
                let url = self
                    .local_supervisor
                    .as_ref()
                    .map(|s| s.access_url())
                    .or_else(|| {
                        self.servers
                            .get(&self.active_server_id)
                            .map(|c| c.profile.access_url())
                    });
                if let Some(url) = url {
                    let _ = open::that(url);
                }
            }
            TrayAction::CopyUrl => {
                let url = self
                    .local_supervisor
                    .as_ref()
                    .map(|s| s.access_url())
                    .or_else(|| {
                        self.servers
                            .get(&self.active_server_id)
                            .map(|c| c.profile.access_url())
                    });
                if let Some(url) = url {
                    cx.write_to_clipboard(ClipboardItem::new_string(url));
                }
            }
            TrayAction::OpenSettings => {
                crate::system::window_ext::show_and_focus_window(window, cx);
                self.restore_session_after_show(cx);
                if self.open_path_modal.open {
                    self.open_path_modal.close();
                }
                if self.file_viewer_modal.open {
                    self.file_viewer_modal.hide_and_drop_webview(cx);
                    self.file_viewer_modal.close();
                }
                self.open_settings_modal(window, cx);
            }
            TrayAction::CheckForUpdates => {
                crate::system::window_ext::show_and_focus_window(window, cx);
                self.restore_session_after_show(cx);
                self.trigger_manual_update_check(cx);
            }
            TrayAction::ViewLogs => {
                self.open_log_file();
            }
            TrayAction::Quit => {
                self.request_quit_application(window, cx);
            }
        }
    }

    pub fn active_local_session_count(&self) -> usize {
        self.local_supervisor
            .as_ref()
            .map(|s| s.session_count())
            .unwrap_or(0)
    }

    pub fn request_quit_application(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        let active = self.active_local_session_count();
        if active > 0 {
            crate::system::window_ext::show_and_focus_window(window, cx);
            self.restore_session_after_show(cx);
            if self.open_path_modal.open {
                self.open_path_modal.close();
            }
            if self.file_viewer_modal.open {
                self.file_viewer_modal.hide_and_drop_webview(cx);
                self.file_viewer_modal.close();
            }
            self.pending_focus_terminal = false;
            self.quit_confirm_modal.active_sessions = active;
            self.quit_confirm_modal.open = true;
            window.focus(&self.focus_handle, cx);
            cx.notify();
        } else {
            self.confirm_quit_with_choice(false, cx);
        }
    }

    pub fn close_quit_confirm_modal(&mut self, cx: &mut Context<Self>) {
        self.quit_confirm_modal.open = false;
        self.pending_focus_terminal = true;
        cx.notify();
    }

    pub fn confirm_quit_with_choice(&mut self, save_sessions: bool, cx: &mut Context<Self>) {
        self.quit_confirm_modal.open = false;
        if let Some(snap_path) = crate::local_server::default_snapshot_path() {
            if save_sessions {
                if let Some(sup) = &self.local_supervisor
                    && let Err(err) = sup.save_sessions_snapshot(&snap_path)
                {
                    tracing::warn!(
                        error = %format!("{err:#}"),
                        "Failed to save sessions snapshot on quit"
                    );
                }
            } else {
                gateterm_server::session::persist::clear_snapshot(&snap_path);
            }
        }
        self.cancel_active_update_download();
        if let Some(daily) = self.update_daily_task.take() {
            daily.abort();
        }
        self.quitting = true;
        self.shutdown_all_connections(cx);
        cx.quit();
    }

    pub fn close_hooks_onboarding_modal(&mut self, cx: &mut Context<Self>) {
        self.hooks_onboarding_modal.open = false;
        self.pending_focus_terminal = true;
        cx.notify();
    }

    pub fn accept_hooks_onboarding_to_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hooks_onboarding_modal.open = false;
        self.settings_modal.section = super::settings_modal::SettingsSection::AgentHooks;
        self.open_settings_modal(window, cx);
    }

    fn maybe_check_hooks_onboarding(&mut self, cx: &mut Context<Self>) {
        if self.config.hooks_prompted
            || std::env::var("GATETERM_SKIP_ONBOARDING").ok().as_deref() == Some("1")
        {
            return;
        }
        let Some((listen_port, install_enabled)) = self.local_supervisor.as_ref().and_then(|sup| {
            sup.listen_addr()
                .map(|addr| (addr.port(), sup.agents_install_enabled()))
        }) else {
            return;
        };

        let task = Tokio::spawn_result(cx, async move {
            tokio::task::spawn_blocking(move || {
                let env = gateterm_server::agent::detect::DetectEnv::current();
                let statuses = gateterm_server::agent::scan(&env, listen_port);
                decide_hooks_onboarding(false, install_enabled, &statuses)
            })
            .await
            .map_err(|e| anyhow::anyhow!("Agent hooks onboarding scan panicked: {e}"))
        });

        cx.spawn(async move |this, cx| {
            if let Ok(decision) = task.await {
                let _ = this.update(cx, |this, cx| {
                    if this.config.hooks_prompted || this.quitting {
                        return;
                    }
                    match decision {
                        OnboardingDecision::SkipAlreadyPrompted
                        | OnboardingDecision::SkipDisabled => {}
                        OnboardingDecision::MarkSilentInstalled => {
                            this.config.hooks_prompted = true;
                            let _ = this.config.save();
                        }
                        OnboardingDecision::PromptUser => {
                            this.config.hooks_prompted = true;
                            let _ = this.config.save();
                            this.hooks_onboarding_modal.open = true;
                            cx.notify();
                        }
                    }
                });
            }
        })
        .detach();
    }

    pub fn refresh_tray_status(&mut self) {
        let session_count = self
            .servers
            .get(LOCAL_SERVER_ID)
            .map(|c| c.sessions.len())
            .unwrap_or(0);
        let line = if let Some(sup) = &self.local_supervisor {
            let addr_str = sup
                .listen_addr()
                .map(|a| a.to_string())
                .unwrap_or_else(|| self.config.embedded_listen.clone());
            match self.locale {
                Locale::ZhCn => format!("gateterm · {addr_str} · {session_count} 个会话"),
                Locale::En => {
                    let word = if session_count == 1 {
                        "session"
                    } else {
                        "sessions"
                    };
                    format!("gateterm · {addr_str} · {session_count} {word}")
                }
            }
        } else {
            self.locale
                .t("gateterm · 内置服务已停止", "gateterm · embedded server stopped")
                .to_string()
        };
        if let Some(tray) = &mut self.system_tray {
            tray.set_status(&line);
        }
    }

    pub fn refresh_pairing_from_supervisor(&mut self) {
        let listen = self
            .local_supervisor
            .as_ref()
            .and_then(|s| s.listen_addr())
            .or_else(|| {
                self.config
                    .embedded_listen
                    .trim()
                    .parse::<std::net::SocketAddr>()
                    .ok()
            });
        let token = self
            .local_supervisor
            .as_ref()
            .map(|s| s.token().to_string())
            .unwrap_or_else(|| self.config.embedded_token.clone());
        let title = self.local_supervisor.as_ref().and_then(|s| s.web_title());
        self.settings_modal
            .pairing
            .refresh(listen, Some(token.as_str()), title.as_deref());
    }

    pub fn start_embedded_server_async(&mut self, cx: &mut Context<Self>) {
        let listen_addr: std::net::SocketAddr = self
            .config
            .embedded_listen
            .trim()
            .parse()
            .unwrap_or_else(|_| "127.0.0.1:17683".parse().unwrap());
        let token = self.config.embedded_token.clone();
        let configured_title = self.settings_modal.server_summary.web_title.clone();
        let is_initial_boot = !self.initial_embedded_boot_done;
        self.initial_embedded_boot_done = true;
        let prev = self.local_supervisor.take();

        if let Some(conn) = self.servers.get_mut(LOCAL_SERVER_ID) {
            conn.state = WsConnectionState::Connecting;
        }
        cx.notify();

        let task = Tokio::spawn_result(cx, async move {
            let mut sup = match prev {
                Some(existing) => existing,
                None => {
                    let fresh = LocalServerSupervisor::from_system_config();
                    if configured_title.is_some() {
                        fresh.set_web_title(configured_title);
                    }
                    fresh
                }
            };
            sup.start_or_rebind(listen_addr, token).await?;
            let restored_ids = if is_initial_boot {
                if let Some(snap_path) = crate::local_server::default_snapshot_path() {
                    sup.restore_saved_sessions(&snap_path).await
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };
            Ok((sup, restored_ids))
        });

        cx.spawn(async move |this, cx| {
            match task.await {
                Ok((supervisor, restored_ids)) => {
                    let base_url = supervisor.base_url();
                    let token = supervisor.token().to_string();
                    let _ = this.update(cx, |this, cx| {
                        this.local_supervisor = Some(supervisor);
                        if !restored_ids.is_empty() {
                            this.restored_local_session_ids = restored_ids;
                        }
                        if let Some(conn) = this.servers.get_mut(LOCAL_SERVER_ID) {
                            conn.profile.base_url = base_url;
                            conn.profile.token = token;
                        } else {
                            let mut profile = ServerProfile::embedded_default();
                            profile.base_url = base_url;
                            profile.token = token;
                            this.servers
                                .insert(LOCAL_SERVER_ID.to_string(), ServerConnection::new(profile));
                        }
                        this.refresh_pairing_from_supervisor();
                        this.refresh_tray_status();
                        this.connect_server(LOCAL_SERVER_ID, cx);
                        if is_initial_boot {
                            this.maybe_check_hooks_onboarding(cx);
                        }
                        if this.settings_modal.open
                            && this.settings_modal.section
                                == super::settings_modal::SettingsSection::Mcp
                        {
                            this.refresh_selected_mcp_status(cx);
                        }
                    });
                }
                Err(err) => {
                    tracing::error!("Failed to start embedded gateterm-server: {err:#}");
                    let _ = this.update(cx, |this, cx| {
                        if let Some(conn) = this.servers.get_mut(LOCAL_SERVER_ID) {
                            conn.state =
                                WsConnectionState::Error(format!("Embedded server error: {err}"));
                        }
                        this.refresh_tray_status();
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    pub fn connect_server(&mut self, server_id: &str, cx: &mut Context<Self>) {
        let Some(conn) = self.servers.get_mut(server_id) else {
            return;
        };
        if let Some(old_tx) = conn.cmd_tx.take() {
            let _ = old_tx.send(WsCommand::Disconnect);
        }

        let profile = conn.profile.clone();
        conn.http = Some(GateHttpClient::new(
            profile.http_base_url(),
            profile.token.clone(),
        ));

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();

        let handle = Tokio::handle(cx);
        let _guard = handle.enter();
        let _join = spawn_ws_worker(profile.ws_url(), profile.token.clone(), cmd_rx, ev_tx);

        conn.cmd_tx = Some(cmd_tx);
        conn.state = WsConnectionState::Connecting;

        let srv_id = profile.id.clone();
        let worker_task = cx.spawn(async move |this, cx| {
            while let Some(evt) = ev_rx.recv().await {
                let id_clone = srv_id.clone();
                let Ok(()) = this.update(cx, |this, cx| {
                    this.handle_ws_event(id_clone, evt, cx);
                }) else {
                    break;
                };
            }
        });
        conn._worker_task = Some(worker_task);
        cx.notify();
    }

    pub fn disconnect_server(&mut self, server_id: &str, cx: &mut Context<Self>) {
        let views_to_close: Vec<Entity<TerminalView>> = self
            .channel_views
            .iter()
            .filter_map(|((srv, _), v)| (srv == server_id).then(|| v.clone()))
            .collect();
        for view in views_to_close {
            if let Some(idx) = self
                .tabs
                .iter()
                .position(|t| t.root.contains_terminal(&view))
            {
                self.close_pane_or_tab(idx, Some(view), cx);
            } else {
                self.detach_terminal_view(&view, cx);
            }
        }
        self.inline_image_cache
            .borrow_mut()
            .remove_for_server(server_id);
        if self.open_path_modal.open && self.open_path_modal.server_id == server_id {
            self.open_path_modal.close();
        }
        if self.file_viewer_modal.open
            && self
                .file_viewer_modal
                .current_entry()
                .is_some_and(|e| e.request.server_id == server_id)
        {
            self.file_viewer_modal.hide_and_drop_webview(cx);
            self.file_viewer_modal.close();
        }
        if let Some(conn) = self.servers.get_mut(server_id) {
            if let Some(tx) = conn.cmd_tx.take() {
                let _ = tx.send(WsCommand::Disconnect);
            }
            conn._worker_task = None;
            conn.state = WsConnectionState::Disconnected;
            conn.reset_agent_refresh_state();
            cx.notify();
        }
    }

    pub fn select_server(&mut self, server_id: &str, cx: &mut Context<Self>) {
        if self.active_server_id == server_id && !self.tabs.is_empty() {
            return;
        }
        self.active_server_id = server_id.to_string();
        self.detach_all_tabs(cx);
        if !self.window_hidden_to_tray {
            let first_sid = self
                .servers
                .get(server_id)
                .and_then(|c| c.sessions.first().map(|s| s.id));
            if let Some(sid) = first_sid {
                self.open_session_in_new_tab(server_id, sid, cx);
            }
        }
        cx.notify();
    }

    fn handle_ws_event(&mut self, server_id: String, event: WsEvent, cx: &mut Context<Self>) {
        match event {
            WsEvent::Connecting => {
                if let Some(conn) = self.servers.get_mut(&server_id) {
                    conn.state = WsConnectionState::Connecting;
                }
                cx.notify();
            }
            WsEvent::Reconnecting => {
                if let Some(conn) = self.servers.get_mut(&server_id) {
                    conn.state = WsConnectionState::Reconnecting;
                }
                cx.notify();
            }
            WsEvent::Disconnected => {
                if let Some(conn) = self.servers.get_mut(&server_id) {
                    conn.state = WsConnectionState::Disconnected;
                    conn.reset_agent_refresh_state();
                }
                cx.notify();
            }
            WsEvent::FatalAuthError(err) => {
                if let Some(conn) = self.servers.get_mut(&server_id) {
                    conn.state = WsConnectionState::Error(err);
                    conn.reset_agent_refresh_state();
                }
                cx.notify();
            }
            WsEvent::Connected {
                os,
                win32_input_mode,
                cloud_server_id,
            } => {
                if let Some(conn) = self.servers.get_mut(&server_id) {
                    conn.state = WsConnectionState::Connected;
                    conn.server_os = os.clone();
                    conn.win32_input_mode = win32_input_mode;
                    conn.cloud_server_id = cloud_server_id;
                    conn.agent_revision = conn.agent_revision.wrapping_add(1);
                    conn.reset_agent_refresh_state();
                }
                if self.open_path_modal.open && self.open_path_modal.server_id == server_id {
                    self.open_path_modal.server_os = os.clone();
                }
                for ((srv, _), view) in &self.channel_views {
                    if srv == &server_id {
                        let os_clone = os.clone();
                        view.update(cx, |v, _| {
                            v.server_os = os_clone;
                            v.win32_input_mode = win32_input_mode;
                        });
                    }
                }
                self.refresh_server_aux_data(&server_id, cx);
                cx.notify();
            }
            WsEvent::ChannelData { channel, payload } => {
                if let Some(view) = self.channel_views.get(&(server_id, channel)).cloned() {
                    view.update(cx, |v, cx| {
                        v.write_output(&payload, cx);
                    });
                }
            }
            WsEvent::Control(msg) => {
                self.handle_server_control_msg(server_id, msg, cx);
            }
        }
    }

    fn handle_server_control_msg(
        &mut self,
        server_id: String,
        msg: ServerMsg,
        cx: &mut Context<Self>,
    ) {
        match msg {
            ServerMsg::Sessions { sessions } => {
                let mut should_create_initial = false;
                let mut first_session_to_open: Option<u64> = None;

                if let Some(conn) = self.servers.get_mut(&server_id) {
                    conn.sessions = sessions;
                    if !self.window_hidden_to_tray
                        && server_id == self.active_server_id
                        && self.tabs.is_empty()
                    {
                        if server_id == LOCAL_SERVER_ID
                            && !self.restored_local_session_ids.is_empty()
                        {
                            let restored = std::mem::take(&mut self.restored_local_session_ids);
                            conn.auto_created_initial = true;
                            first_session_to_open = restored
                                .into_iter()
                                .find(|id| conn.sessions.iter().any(|s| s.id == *id))
                                .or_else(|| conn.sessions.first().map(|s| s.id));
                        } else if let Some(first) = conn.sessions.first() {
                            first_session_to_open = Some(first.id);
                        } else if !conn.auto_created_initial {
                            conn.auto_created_initial = true;
                            should_create_initial = true;
                        }
                    }
                }

                if let Some(sid) = first_session_to_open {
                    self.open_session_in_new_tab(&server_id, sid, cx);
                } else if should_create_initial {
                    self.create_new_session(&server_id, None, None, None, None, cx);
                }
                if server_id == LOCAL_SERVER_ID {
                    self.refresh_tray_status();
                }
                cx.notify();
            }
            ServerMsg::SessionEvent { event, session } => {
                let mut newly_created_id = None;
                let mut closed_session_id = None;
                if let Some(conn) = self.servers.get_mut(&server_id) {
                    match event {
                        SessionEventKind::Created => {
                            if !conn.sessions.iter().any(|s| s.id == session.id) {
                                conn.sessions.push(session.clone());
                            }
                            newly_created_id = Some(session.id);
                        }
                        SessionEventKind::Renamed => {
                            if let Some(existing) =
                                conn.sessions.iter_mut().find(|s| s.id == session.id)
                            {
                                existing.name = session.name.clone();
                            }
                            for ((srv, _), view) in &self.channel_views {
                                if srv == &server_id && view.read(cx).session_id == session.id {
                                    let new_name = session.name.clone();
                                    view.update(cx, |v, cx| {
                                        v.session_name = new_name;
                                        cx.notify();
                                    });
                                }
                            }
                        }
                        SessionEventKind::Closed => {
                            conn.sessions.retain(|s| s.id != session.id);
                            closed_session_id = Some(session.id);
                        }
                    }
                }

                if let Some(closed_sid) = closed_session_id {
                    self.close_views_for_session(&server_id, closed_sid, cx);
                    self.open_fallback_session_if_needed(&server_id, cx);
                }

                if let Some(sid) = newly_created_id {
                    let split = self.pending_create_split.remove(&server_id).flatten();
                    if !self.window_hidden_to_tray {
                        if let Some(axis) = split {
                            self.split_active_tab_with_session(&server_id, sid, axis, cx);
                        } else if server_id == self.active_server_id {
                            let already_attached = self
                                .channel_views
                                .iter()
                                .any(|((srv, _), v)| srv == &server_id && v.read(cx).session_id == sid);
                            if !already_attached {
                                self.open_session_in_new_tab(&server_id, sid, cx);
                            }
                        }
                    }
                }
                if server_id == LOCAL_SERVER_ID {
                    self.refresh_tray_status();
                }
                cx.notify();
            }
            ServerMsg::Attached { channel, mode, .. } => {
                if mode == AttachMode::Resync {
                    if let Some(view) = self.channel_views.get(&(server_id, channel)).cloned() {
                        view.update(cx, |v, cx| {
                            v.reset_terminal(cx);
                        });
                    }
                }
            }
            ServerMsg::Resized {
                channel,
                cols,
                rows,
            } => {
                if let Some(view) = self.channel_views.get(&(server_id, channel)).cloned() {
                    view.update(cx, |v, cx| {
                        v.apply_authoritative_resize(cols, rows, cx);
                    });
                }
            }
            ServerMsg::ResyncBegin { channel } => {
                if let Some(view) = self.channel_views.get(&(server_id, channel)).cloned() {
                    view.update(cx, |v, cx| {
                        v.reset_terminal(cx);
                    });
                }
            }
            ServerMsg::ResyncEnd { .. } | ServerMsg::PreviewData { .. } => {}
            // 服务端只把剪贴板发给最近一次输入的那个 attach(即本端),这里只需确认
            // channel 确实是我们开着的视图,防止过期 channel 改剪贴板。
            ServerMsg::Clipboard { channel, text } => {
                if self.channel_views.contains_key(&(server_id.clone(), channel)) {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            ServerMsg::SessionExited { id, channel, .. } => {
                if let Some(conn) = self.servers.get_mut(&server_id) {
                    conn.sessions.retain(|s| s.id != id);
                }
                if let Some(view) = self.channel_views.get(&(server_id.clone(), channel)).cloned() {
                    view.update(cx, |v, cx| {
                        v.mark_exited(cx);
                    });
                    if let Some(idx) = self
                        .tabs
                        .iter()
                        .position(|t| t.root.contains_terminal(&view))
                    {
                        self.close_pane_or_tab(idx, Some(view), cx);
                    } else {
                        self.detach_terminal_view(&view, cx);
                    }
                }
                self.open_fallback_session_if_needed(&server_id, cx);
                if server_id == LOCAL_SERVER_ID {
                    self.refresh_tray_status();
                }
                cx.notify();
            }
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session,
                state,
                pending,
                detail,
                unread_done,
                progress,
            } => {
                let mut need_pending_refresh = pending.as_deref().is_some_and(|p| !p.is_empty());
                let mut need_agent_refresh = false;
                if let Some(conn) = self.servers.get_mut(&server_id) {
                    conn.agent_revision = conn.agent_revision.wrapping_add(1);
                    let ev = AgentSessionInfo {
                        agent_id,
                        agent_session_id,
                        session,
                        state,
                        detail,
                        cwd: None,
                        pending,
                        supports_transcript: false,
                        unread_done,
                        progress,
                    };
                    let key = ev.key();
                    let is_new_key = !conn.agent_sessions.contains_key(&key);
                    apply_agent_event(&mut conn.agent_sessions, ev);
                    if state == AgentState::Done {
                        conn.unhydrated_agent_keys.remove(&key);
                    } else {
                        if is_new_key {
                            conn.unhydrated_agent_keys.insert(key);
                        }
                        let elapsed_ms = conn
                            .agent_refresh_last_exhausted_at
                            .map(|t| t.elapsed().as_millis().min(u64::MAX as u128) as u64);
                        if should_refresh_agents_on_event(
                            is_new_key,
                            !conn.unhydrated_agent_keys.is_empty(),
                            conn.agent_refresh_in_flight,
                            elapsed_ms,
                        ) {
                            need_agent_refresh = true;
                        }
                    }
                    if state != AgentState::Waiting {
                        need_pending_refresh = true;
                    }
                }
                if need_agent_refresh {
                    self.refresh_agent_sessions(&server_id, cx);
                }
                if need_pending_refresh {
                    self.refresh_pending_requests(&server_id, cx);
                }
                if let Some(sid) = session {
                    if let Some(tab) = self.tabs.get(self.active_tab_idx) {
                        if tab.view_mode == TabViewMode::Chat
                            && tab.active_session_key(cx) == (server_id.clone(), sid)
                        {
                            self.fetch_chat_messages(server_id, sid, false, cx);
                        }
                    }
                }
                cx.notify();
            }
            ServerMsg::Error { message, .. } => {
                tracing::warn!("Server error from {server_id}: {message}");
            }
            ServerMsg::HelloOk { .. } => {}
        }
    }

    pub fn refresh_server_aux_data(&mut self, server_id: &str, cx: &mut Context<Self>) {
        let Some((http, expected_rev, expected_epoch)) = self.servers.get(server_id).and_then(|s| {
            s.http
                .clone()
                .map(|h| (h, s.agent_revision, s.agent_refresh_epoch))
        }) else {
            return;
        };
        let srv_id = server_id.to_string();
        let task = Tokio::spawn_result(cx, async move {
            let launchers = http.fetch_launchers().await.unwrap_or_default();
            let agents = http.fetch_agent_sessions().await.ok();
            let pending = http.fetch_pending().await.unwrap_or_default();
            Ok((launchers, agents, pending))
        });

        cx.spawn(async move |this, cx| {
            if let Ok((launchers, agents_opt, pending)) = task.await {
                let _ = this.update(cx, |this, cx| {
                    let mut refetch_agents = false;
                    if let Some(conn) = this.servers.get_mut(&srv_id) {
                        conn.launchers = launchers;
                        if let Some(agents_resp) = agents_opt {
                            if conn.agent_refresh_epoch == expected_epoch {
                                if should_apply_agent_snapshot(expected_rev, conn.agent_revision) {
                                    conn.transcript_enabled = agents_resp.transcript_enabled;
                                    replace_all_agents(
                                        &mut conn.agent_sessions,
                                        agents_resp.sessions,
                                    );
                                    conn.unhydrated_agent_keys.clear();
                                    conn.agent_refresh_mismatch_retries = 0;
                                    conn.agent_refresh_last_exhausted_at = None;
                                } else {
                                    refetch_agents = true;
                                }
                            }
                        }
                        conn.pending_requests = pending;
                    }
                    cx.notify();
                    if refetch_agents {
                        this.refresh_agent_sessions(&srv_id, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn refresh_agent_sessions(&mut self, server_id: &str, cx: &mut Context<Self>) {
        let Some(conn) = self.servers.get_mut(server_id) else {
            return;
        };
        conn.agent_refresh_mismatch_retries = 0;
        conn.agent_refresh_last_exhausted_at = None;
        if conn.agent_refresh_in_flight {
            conn.agent_refresh_again = true;
            return;
        }
        self.spawn_agent_sessions_refresh(server_id, None, cx);
    }

    fn spawn_agent_sessions_refresh(
        &mut self,
        server_id: &str,
        delay_ms: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.servers.get_mut(server_id) else {
            return;
        };
        let Some(http) = conn.http.clone() else {
            conn.agent_refresh_in_flight = false;
            return;
        };
        conn.agent_refresh_in_flight = true;
        conn.agent_refresh_again = false;
        let epoch = conn.agent_refresh_epoch;
        let srv_id = server_id.to_string();

        if let Some(ms) = delay_ms {
            let timer = Tokio::spawn(cx, async move {
                tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            });
            cx.spawn(async move |this, cx| {
                let _ = timer.await;
                let _ = this.update(cx, |this, cx| {
                    let Some(conn) = this.servers.get(&srv_id) else {
                        return;
                    };
                    if conn.agent_refresh_epoch != epoch {
                        return;
                    }
                    this.spawn_agent_sessions_refresh(&srv_id, None, cx);
                });
            })
            .detach();
            return;
        }

        let expected_rev = conn.agent_revision;
        let task = Tokio::spawn_result(cx, async move { http.fetch_agent_sessions().await });

        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let mut applied = false;
                let mut next_delay: Option<Option<u64>> = None;
                if let Some(conn) = this.servers.get_mut(&srv_id) {
                    if conn.agent_refresh_epoch != epoch {
                        return;
                    }
                    conn.agent_refresh_in_flight = false;
                    let queued = std::mem::take(&mut conn.agent_refresh_again);
                    match result {
                        Ok(agents_resp) => {
                            if should_apply_agent_snapshot(expected_rev, conn.agent_revision) {
                                conn.transcript_enabled = agents_resp.transcript_enabled;
                                replace_all_agents(
                                    &mut conn.agent_sessions,
                                    agents_resp.sessions,
                                );
                                conn.unhydrated_agent_keys.clear();
                                conn.agent_refresh_mismatch_retries = 0;
                                conn.agent_refresh_last_exhausted_at = None;
                                applied = true;
                                if queued {
                                    next_delay = Some(None);
                                }
                            } else if let Some(backoff_ms) =
                                next_agent_refresh_backoff_ms(conn.agent_refresh_mismatch_retries)
                            {
                                conn.agent_refresh_mismatch_retries =
                                    conn.agent_refresh_mismatch_retries.saturating_add(1);
                                next_delay = Some(Some(backoff_ms));
                            } else {
                                conn.agent_refresh_last_exhausted_at = Some(Instant::now());
                            }
                        }
                        Err(_) => {
                            if queued {
                                next_delay = Some(None);
                            } else {
                                conn.agent_refresh_last_exhausted_at = Some(Instant::now());
                            }
                        }
                    }
                }
                if applied {
                    cx.notify();
                }
                if let Some(delay) = next_delay {
                    this.spawn_agent_sessions_refresh(&srv_id, delay, cx);
                }
            });
        })
        .detach();
    }

    pub fn refresh_pending_requests(&mut self, server_id: &str, cx: &mut Context<Self>) {
        let Some(http) = self.servers.get(server_id).and_then(|s| s.http.clone()) else {
            return;
        };
        let srv_id = server_id.to_string();
        let task = Tokio::spawn_result(cx, async move { http.fetch_pending().await });
        cx.spawn(async move |this, cx| {
            if let Ok(pending) = task.await {
                let _ = this.update(cx, |this, cx| {
                    if let Some(conn) = this.servers.get_mut(&srv_id) {
                        conn.pending_requests = pending;
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn create_new_session(
        &mut self,
        server_id: &str,
        name: Option<String>,
        command: Option<Vec<String>>,
        cwd: Option<String>,
        split: Option<SplitAxis>,
        cx: &mut Context<Self>,
    ) {
        self.pending_create_split
            .insert(server_id.to_string(), split);
        if let Some(conn) = self.servers.get(server_id) {
            conn.send_client_msg(ClientMsg::NewSession { name, command, cwd });
        }
        self.new_session_modal.open = false;
        cx.notify();
    }

    pub fn open_new_session_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_session_modal.open = true;
        self.new_session_modal.selected_index = 0;
        self.pending_focus_terminal = true;
        self.new_session_filter_input.update(cx, |s, cx| {
            s.set_value("", window, cx);
        });
        let fh = self.new_session_filter_input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    pub fn launch_selected_from_new_session_modal(&mut self, cx: &mut Context<Self>) {
        if !self.new_session_modal.open {
            return;
        }
        let srv_id = self.active_server_id.clone();
        let query = self.new_session_filter_input.read(cx).value().to_string();
        let items = self
            .servers
            .get(&srv_id)
            .map(|c| filtered_launchers(&c.launchers, &query))
            .unwrap_or_default();
        self.new_session_modal.open = false;
        if let Some(item) = items
            .get(self.new_session_modal.selected_index)
            .or_else(|| items.first())
        {
            let name = Some(item.name.clone());
            let cmd = (!item.command.is_empty()).then(|| item.command.clone());
            let cwd = item.cwd.clone();
            self.create_new_session(&srv_id, name, cmd, cwd, None, cx);
        } else {
            self.create_new_session(&srv_id, None, None, None, None, cx);
        }
    }

    pub fn toggle_terminal_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_search_open = !self.terminal_search_open;
        if self.terminal_search_open {
            let fh = self.terminal_search_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
            let q = self.terminal_search_input.read(cx).value().to_string();
            if let Some(tab) = self.tabs.get(self.active_tab_idx) {
                let view = tab.active_terminal.clone();
                view.update(cx, |v, cx| v.update_search_query(&q, cx));
            }
        } else {
            if let Some(tab) = self.tabs.get(self.active_tab_idx) {
                let view = tab.active_terminal.clone();
                view.update(cx, |v, cx| v.clear_search(cx));
                tab.focus_active(window, cx);
            }
        }
        cx.notify();
    }

    fn spawn_terminal_view_for_session(
        &mut self,
        server_id: &str,
        session_id: u64,
        cx: &mut Context<Self>,
    ) -> Option<Entity<TerminalView>> {
        let conn = self.servers.get(server_id)?;
        let cmd_tx = conn.cmd_tx.clone()?;
        let session_name = conn
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| format!("session-{session_id}"));
        let server_os = conn.server_os.clone();
        let win32_input_mode = conn.win32_input_mode;

        let channel = self.next_channel_id;
        self.next_channel_id = self.next_channel_id.wrapping_add(1).max(1);

        let tx_in = cmd_tx.clone();
        let on_input: crate::terminal::view::InputCallback = Rc::new(move |bytes, _cx| {
            let _ = tx_in.send(WsCommand::Input {
                channel,
                bytes: bytes.to_vec(),
            });
        });

        let palette_id = self.config.palette;
        let tx_resize = cmd_tx.clone();
        let on_resize: crate::terminal::view::ResizeCallback = Rc::new(move |cols, rows, cx| {
            let pal = cx
                .try_global::<TerminalPalette>()
                .copied()
                .unwrap_or_else(|| TerminalPalette::get(palette_id));
            let colors = Some(pal.to_term_colors());
            let _ = tx_resize.send(WsCommand::Resize {
                channel,
                cols,
                rows,
                colors,
            });
        });

        let font_family = self.config.font_family.clone();
        let font_size = self.config.font_size;
        let line_height = self.config.line_height;
        let max_scrollback = self.config.max_scrollback;
        let srv_id = server_id.to_string();
        let srv_for_link = srv_id.clone();
        let weak_for_link = cx.weak_entity();
        let on_open_file_link: crate::terminal::view::OpenFileLinkCallback =
            Rc::new(move |raw_uri, window, cx| {
                if let Some(wb) = weak_for_link.upgrade() {
                    wb.update(cx, |this, cx| {
                        this.open_terminal_file_hyperlink(
                            &srv_for_link,
                            session_id,
                            raw_uri,
                            window,
                            cx,
                        );
                    });
                }
            });
        let http = conn.http.clone();
        let (init_cols, init_rows) = self.last_viewport_size;

        let view = cx.new(|cx| {
            TerminalView::new(
                srv_id,
                session_id,
                session_name,
                channel,
                server_os,
                win32_input_mode,
                font_family,
                font_size,
                line_height,
                max_scrollback,
                cx,
            )
            .with_initial_size(init_cols, init_rows)
            .with_callbacks(on_input, on_resize)
            .with_open_file_link(on_open_file_link)
            .with_http_client(http)
        });

        self.channel_views
            .insert((server_id.to_string(), channel), view.clone());

        let colors = Some(TerminalPalette::get(self.config.palette).to_term_colors());
        let _ = cmd_tx.send(WsCommand::Attach {
            session_id,
            channel,
            cols: init_cols,
            rows: init_rows,
            colors,
        });

        Some(view)
    }

    fn detach_terminal_view(&mut self, view: &Entity<TerminalView>, cx: &App) {
        let term = view.read(cx);
        let (cols, rows) = term.desired_size();
        if cols >= 20 && rows >= 5 {
            self.last_viewport_size = (cols, rows);
        }
        let srv = term.server_id.clone();
        let ch = term.channel;
        self.channel_views.remove(&(srv.clone(), ch));
        if let Some(conn) = self.servers.get(&srv) {
            if let Some(tx) = &conn.cmd_tx {
                let _ = tx.send(WsCommand::Detach { channel: ch });
            }
        }
    }

    pub fn detach_all_tabs(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(self.active_tab_idx) {
            self.last_remembered_session = Some(tab.active_session_key(cx));
        }
        let removed_tabs = std::mem::take(&mut self.tabs);
        self.active_tab_idx = 0;
        for tab in removed_tabs {
            for v in tab.root.terminals() {
                self.detach_terminal_view(&v, cx);
            }
        }
        cx.notify();
    }

    pub fn restore_session_after_show(&mut self, cx: &mut Context<Self>) {
        self.window_hidden_to_tray = false;
        if !self.tabs.is_empty() {
            return;
        }
        let srv_id = self.active_server_id.clone();
        let sid_opt = self.servers.get(&srv_id).and_then(|conn| {
            if let Some((ref rem_srv, rem_sid)) = self.last_remembered_session {
                if rem_srv == &srv_id && conn.sessions.iter().any(|s| s.id == rem_sid) {
                    return Some(rem_sid);
                }
            }
            conn.sessions.first().map(|s| s.id)
        });
        if let Some(sid) = sid_opt {
            self.open_session_in_new_tab(&srv_id, sid, cx);
        }
    }

    pub fn shutdown_all_connections(&mut self, cx: &mut Context<Self>) {
        self.open_path_modal.close();
        self.file_viewer_modal.hide_and_drop_webview(cx);
        self.file_viewer_modal.close();
        self.detach_all_tabs(cx);
        let srv_ids: Vec<String> = self.servers.keys().cloned().collect();
        for srv_id in srv_ids {
            self.disconnect_server(&srv_id, cx);
        }
        if let Some(mut sup) = self.local_supervisor.take() {
            sup.shutdown_all();
        }
    }

    fn open_fallback_session_if_needed(&mut self, server_id: &str, cx: &mut Context<Self>) {
        if self.window_hidden_to_tray || !self.tabs.is_empty() || server_id != self.active_server_id
        {
            return;
        }
        let next_sid = self
            .servers
            .get(server_id)
            .and_then(|c| c.sessions.first().map(|s| s.id));
        if let Some(sid) = next_sid {
            self.open_session_in_new_tab(server_id, sid, cx);
        }
    }

    pub fn open_session_in_new_tab(
        &mut self,
        server_id: &str,
        session_id: u64,
        cx: &mut Context<Self>,
    ) {
        self.detach_all_tabs(cx);
        let Some(view) = self.spawn_terminal_view_for_session(server_id, session_id, cx) else {
            return;
        };
        self.last_remembered_session = Some((server_id.to_string(), session_id));
        let tab_id = self.next_tab_id;
        self.next_tab_id += 1;
        self.tabs.push(WorkspaceTab::new(tab_id, view));
        self.active_tab_idx = self.tabs.len() - 1;
        self.pending_focus_terminal = true;
        cx.notify();
    }

    pub fn split_active_tab_with_session(
        &mut self,
        server_id: &str,
        session_id: u64,
        axis: SplitAxis,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.is_empty() {
            self.open_session_in_new_tab(server_id, session_id, cx);
            return;
        }
        let Some(new_view) = self.spawn_terminal_view_for_session(server_id, session_id, cx) else {
            return;
        };
        if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
            let target = tab.active_terminal.clone();
            if tab.root.split_target(&target, new_view.clone(), axis) {
                tab.active_terminal = new_view;
                tab.zoomed_terminal = None;
                tab.view_mode = TabViewMode::Terminal;
            }
        }
        self.pending_focus_terminal = true;
        cx.notify();
    }

    pub fn attach_or_focus_session(
        &mut self,
        server_id: &str,
        session_id: u64,
        split: Option<SplitAxis>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(axis) = split {
            self.split_active_tab_with_session(server_id, session_id, axis, cx);
            if let Some(tab) = self.tabs.get(self.active_tab_idx) {
                tab.focus_active(window, cx);
            }
            return;
        }

        if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
            if let Some(found) = tab.root.terminals().into_iter().find(|v| {
                let term = v.read(cx);
                term.server_id == server_id && term.session_id == session_id
            }) {
                tab.active_terminal = found.clone();
                found.update(cx, |v, cx| v.force_send_resize(cx));
                tab.focus_active(window, cx);
                cx.notify();
                return;
            }
        }

        self.open_session_in_new_tab(server_id, session_id, cx);
        if let Some(tab) = self.tabs.get(self.active_tab_idx) {
            tab.focus_active(window, cx);
        }
    }

    pub fn close_pane_or_tab(
        &mut self,
        tab_idx: usize,
        target_opt: Option<Entity<TerminalView>>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return;
        };
        let target = target_opt.unwrap_or_else(|| tab.active_terminal.clone());

        match tab.root.remove_terminal(&target) {
            Ok(true) => {
                tab.active_terminal = tab.root.first_terminal();
                tab.zoomed_terminal = None;
                self.detach_terminal_view(&target, cx);
            }
            Err(()) => {
                let removed_tab = self.tabs.remove(tab_idx);
                for v in removed_tab.root.terminals() {
                    self.detach_terminal_view(&v, cx);
                }
                if self.active_tab_idx >= self.tabs.len() && !self.tabs.is_empty() {
                    self.active_tab_idx = self.tabs.len() - 1;
                }
            }
            Ok(false) => {}
        }
        cx.notify();
    }

    pub fn close_views_for_session(
        &mut self,
        server_id: &str,
        session_id: u64,
        cx: &mut Context<Self>,
    ) {
        let matching_views: Vec<Entity<TerminalView>> = self
            .channel_views
            .values()
            .filter(|v| {
                let t = v.read(cx);
                t.server_id == server_id && t.session_id == session_id
            })
            .cloned()
            .collect();
        for view in matching_views {
            if let Some(idx) = self
                .tabs
                .iter()
                .position(|t| t.root.contains_terminal(&view))
            {
                self.close_pane_or_tab(idx, Some(view), cx);
            } else {
                self.detach_terminal_view(&view, cx);
            }
        }
    }

    pub fn kill_session(&mut self, server_id: &str, session_id: u64, cx: &mut Context<Self>) {
        if let Some(conn) = self.servers.get_mut(server_id) {
            conn.sessions.retain(|s| s.id != session_id);
            conn.send_client_msg(ClientMsg::KillSession { id: session_id });
        }
        self.close_views_for_session(server_id, session_id, cx);
        self.open_fallback_session_if_needed(server_id, cx);
        cx.notify();
    }

    pub fn start_rename_session(
        &mut self,
        server_id: String,
        session_id: u64,
        current_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.renaming_session = Some((server_id, session_id));
        self.rename_input.update(cx, |state, cx| {
            state.set_value(current_name, window, cx);
        });
        cx.notify();
    }

    pub fn commit_rename_session(&mut self, cx: &mut Context<Self>) {
        let Some((server_id, session_id)) = self.renaming_session.take() else {
            return;
        };
        let new_name = self.rename_input.read(cx).value().trim().to_string();
        if !new_name.is_empty() {
            if let Some(conn) = self.servers.get(&server_id) {
                conn.send_client_msg(ClientMsg::RenameSession {
                    id: session_id,
                    name: new_name,
                });
            }
        }
        cx.notify();
    }

    pub fn answer_pending_request(
        &mut self,
        server_id: String,
        req_id: String,
        decision: &'static str,
        cx: &mut Context<Self>,
    ) {
        let Some(http) = self.servers.get(&server_id).and_then(|s| s.http.clone()) else {
            return;
        };
        let req_id_remove = req_id.clone();
        let srv_id = server_id.clone();
        let task = Tokio::spawn_result(cx, async move {
            http.answer_pending(&req_id, decision, None, None).await
        });

        cx.spawn(async move |this, cx| {
            let _ = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(conn) = this.servers.get_mut(&srv_id) {
                    conn.pending_requests.retain(|r| r.id != req_id_remove);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_active_tab_view_mode(
        &mut self,
        mode: TabViewMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut fetch_target = None;
        if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
            tab.sync_active_from_focus(window, cx);
            tab.view_mode = mode;
            if mode == TabViewMode::Chat {
                fetch_target = Some(tab.active_session_key(cx));
            } else {
                tab.focus_active(window, cx);
            }
        }
        if let Some((srv_id, sid)) = fetch_target {
            self.fetch_chat_messages(srv_id, sid, false, cx);
        }
        cx.notify();
    }

    fn spawn_older_loop<F, Fut>(
        &self,
        initial_cursor: String,
        cx: &mut Context<Self>,
        fetch_page: F,
        mut on_page: impl FnMut(&mut Self, &str, ChatWindow, usize) -> Option<OlderPageStep> + 'static,
        mut on_finish_check: impl FnMut(&mut Self, bool) + 'static,
    ) where
        F: Fn(String) -> Fut + 'static,
        Fut: std::future::Future<Output = ChatWindow> + Send + 'static,
    {
        cx.spawn(async move |this, cx| {
            let mut cursor = initial_cursor;
            let mut pages_fetched = 0usize;
            loop {
                if pages_fetched >= MAX_AUTO_OLDER_PAGES {
                    let _ = this.update(cx, |this, cx| {
                        on_finish_check(this, false);
                        cx.notify();
                    });
                    break;
                }
                let fut = fetch_page(cursor.clone());
                let task = Tokio::spawn_result(cx, async move { Ok(fut.await) });
                let Ok(win) = task.await else {
                    let _ = this.update(cx, |this, cx| {
                        on_finish_check(this, true);
                        cx.notify();
                    });
                    break;
                };
                pages_fetched += 1;
                let mut next_step = None;
                let updated = this.update(cx, |this, cx| {
                    next_step = on_page(this, &cursor, win, pages_fetched);
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
                match next_step {
                    Some(OlderPageStep::Continue { next_cursor }) => cursor = next_cursor,
                    _ => break,
                }
            }
        })
        .detach();
    }

    pub fn refresh_chat_messages(
        &mut self,
        server_id: String,
        session_id: u64,
        cx: &mut Context<Self>,
    ) {
        self.inline_image_cache
            .borrow_mut()
            .invalidate_for_refresh(&server_id, None);
        self.fetch_chat_messages(server_id, session_id, false, cx);
        cx.notify();
    }

    pub fn fetch_chat_messages(
        &mut self,
        server_id: String,
        session_id: u64,
        older: bool,
        cx: &mut Context<Self>,
    ) {
        if older {
            self.start_older_chat_loop(server_id, session_id, cx);
            return;
        }
        let Some(conn) = self.servers.get_mut(&server_id) else {
            return;
        };
        let Some(http) = conn.http.clone() else {
            return;
        };
        let Some(agent) = chat_agent_for_session(&conn.agent_sessions, session_id) else {
            let st = conn.chat_states.entry(session_id).or_default();
            st.fallback_reason = Some("no-transcript-path".to_string());
            st.older_loading = false;
            st.timeline = st.timeline.wrapping_add(1);
            cx.notify();
            return;
        };

        let agent_key = agent.key();
        let st = conn.chat_states.entry(session_id).or_default();
        let switched = st.agent_key.as_deref() != Some(agent_key.as_str());
        if switched {
            st.messages.clear();
            st.cursor.clear();
            st.older_cursor = None;
            st.history_supported = false;
            st.older_loading = false;
            st.older_failed = false;
            st.fallback_reason = None;
            st.timeline = st.timeline.wrapping_add(1);
            st.agent_key = Some(agent_key.clone());
        }

        let after = (!switched && !st.cursor.is_empty()).then(|| st.cursor.clone());
        let is_fresh_request = after.is_none();
        let had_fallback = st.fallback_reason.is_some();
        let request_timeline = st.timeline;

        let agent_id = agent.agent_id.clone();
        let agent_session_id = agent.agent_session_id.clone();

        let task = Tokio::spawn_result(cx, async move {
            Ok(http
                .fetch_messages(&agent_id, &agent_session_id, after.as_deref(), None)
                .await)
        });

        cx.spawn(async move |this, cx| {
            if let Ok(window_data) = task.await {
                let _ = this.update(cx, |this, cx| {
                    let mut should_auto_older = false;
                    if let Some(conn) = this.servers.get_mut(&server_id) {
                        let st = conn.chat_states.entry(session_id).or_default();
                        if st.timeline != request_timeline
                            || st.agent_key.as_deref() != Some(agent_key.as_str())
                        {
                            return;
                        }
                        let is_transcript = matches!(&window_data, ChatWindow::Transcript { .. });
                        let was_reset =
                            matches!(&window_data, ChatWindow::Transcript { reset: true, .. });
                        apply_chat_window(st, window_data, false);
                        should_auto_older = is_transcript
                            && (is_fresh_request || was_reset || had_fallback)
                            && !has_user_prompt(&st.messages)
                            && st.older_cursor.is_some()
                            && !st.older_loading;
                    }
                    if should_auto_older {
                        this.start_older_chat_loop(server_id, session_id, cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn start_older_chat_loop(
        &mut self,
        server_id: String,
        session_id: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.servers.get_mut(&server_id) else {
            return;
        };
        let Some(http) = conn.http.clone() else {
            return;
        };
        let Some(agent) = chat_agent_for_session(&conn.agent_sessions, session_id) else {
            return;
        };
        let agent_key = agent.key();
        let Some(st) = conn.chat_states.get_mut(&session_id) else {
            return;
        };
        if st.older_loading {
            return;
        }
        if st.agent_key.is_none() {
            st.agent_key = Some(agent_key.clone());
        } else if st.agent_key.as_deref() != Some(agent_key.as_str()) {
            return;
        }
        let Some(cursor) = st.older_cursor.clone().filter(|s| !s.is_empty()) else {
            return;
        };
        let timeline = st.timeline;
        st.older_loading = true;
        st.older_failed = false;
        cx.notify();

        let agent_id = agent.agent_id.clone();
        let agent_session_id = agent.agent_session_id.clone();
        let srv_page = server_id.clone();
        let key_page = agent_key.clone();

        self.spawn_older_loop(
            cursor,
            cx,
            move |before| {
                let http = http.clone();
                let aid = agent_id.clone();
                let asid = agent_session_id.clone();
                async move { http.fetch_messages(&aid, &asid, None, Some(&before)).await }
            },
            move |this, requested_before, win, pages_fetched| {
                let conn = this.servers.get_mut(&srv_page)?;
                let current_agent_matches =
                    chat_agent_for_session(&conn.agent_sessions, session_id)
                        .is_some_and(|a| a.key() == key_page);
                let st = conn.chat_states.get_mut(&session_id)?;
                if st.timeline != timeline || st.agent_key.as_deref() != Some(key_page.as_str()) {
                    return None;
                }
                if !current_agent_matches {
                    st.older_loading = false;
                    return None;
                }
                Some(apply_older_page(
                    st,
                    requested_before,
                    win,
                    pages_fetched,
                    MAX_AUTO_OLDER_PAGES,
                    false,
                ))
            },
            move |this, failed| {
                if let Some(conn) = this.servers.get_mut(&server_id) {
                    if let Some(st) = conn.chat_states.get_mut(&session_id) {
                        if st.timeline == timeline
                            && st.agent_key.as_deref() == Some(agent_key.as_str())
                        {
                            st.older_loading = false;
                            if failed {
                                st.older_failed = true;
                            }
                        }
                    }
                }
            },
        );
    }

    pub fn send_chat_prompt_to_session(
        &mut self,
        server_id: &str,
        session_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.chat_prompt_input.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        self.chat_prompt_input.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });

        if let Some(view) = self
            .channel_views
            .values()
            .find(|v| {
                let t = v.read(cx);
                t.server_id == server_id && t.session_id == session_id
            })
            .cloned()
        {
            let mut payload = text.into_bytes();
            payload.push(b'\r');
            view.update(cx, |v, cx| {
                v.send_bytes(&payload, cx);
            });
        }
    }

    pub fn open_terminal_file_hyperlink(
        &mut self,
        server_id: &str,
        session_id: u64,
        raw_uri: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = parse_file_link_target(&raw_uri);
        if target.raw_path.is_empty() {
            return;
        }
        let base_cwd = self.servers.get(server_id).and_then(|conn| {
            conn.sessions
                .iter()
                .find(|s| s.id == session_id)
                .and_then(|s| s.cwd.clone())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    chat_agent_for_session(&conn.agent_sessions, session_id)
                        .and_then(|a| a.cwd)
                        .filter(|s| !s.is_empty())
                })
        });
        self.open_file_viewer(
            FileViewerRequest {
                server_id: server_id.to_string(),
                raw_path: target.raw_path,
                base_cwd,
                base_file: None,
                line_start: target.line_start,
                line_end: target.line_end,
            },
            window,
            cx,
        );
    }

    pub fn open_file_viewer(
        &mut self,
        req: FileViewerRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.file_viewer_modal.hide_and_drop_webview(cx);
        let (generation, resolved_req) = self.file_viewer_modal.open_request(req);
        self.pending_focus_terminal = false;
        if let Some(fh) = &self.file_viewer_modal.focus_handle {
            window.focus(fh, cx);
        }
        self.spawn_file_viewer_load(generation, resolved_req, cx);
        cx.notify();
    }

    pub fn file_viewer_go_back(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.file_viewer_modal.hide_and_drop_webview(cx);
        if let Some((generation, prev_req)) = self.file_viewer_modal.go_back() {
            self.spawn_file_viewer_load(generation, prev_req, cx);
            cx.notify();
        }
    }

    pub fn refresh_file_viewer(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(entry) = self.file_viewer_modal.current_entry() {
            let base_file = self
                .file_viewer_modal
                .meta
                .as_ref()
                .map(|m| m.path.as_str())
                .or(entry.canonical_path.as_deref());
            self.inline_image_cache
                .borrow_mut()
                .invalidate_for_refresh(&entry.request.server_id, base_file);
        }
        self.file_viewer_modal.hide_and_drop_webview(cx);
        if let Some((generation, req)) = self.file_viewer_modal.begin_refresh() {
            self.spawn_file_viewer_load(generation, req, cx);
            cx.notify();
        }
    }

    pub fn view_file_viewer_html_source(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.file_viewer_modal.current_entry().cloned() else {
            return;
        };
        let path = self
            .file_viewer_modal
            .meta
            .as_ref()
            .map(|m| m.path.clone())
            .or(entry.canonical_path)
            .unwrap_or_else(|| entry.request.raw_path.clone());
        let server_id = entry.request.server_id.clone();

        self.file_viewer_modal.hide_and_drop_webview(cx);
        self.file_viewer_modal.load_generation =
            self.file_viewer_modal.load_generation.wrapping_add(1);
        let generation = self.file_viewer_modal.load_generation;
        self.file_viewer_modal.body = FileViewerBody::Loading;
        cx.notify();

        let Some(http) = self.servers.get(&server_id).and_then(|s| s.http.clone()) else {
            self.file_viewer_modal.apply_error(
                generation,
                FileApiError::Network(
                    self.locale
                        .t("服务器未连接", "Server is not connected")
                        .to_string(),
                ),
            );
            cx.notify();
            return;
        };

        let task = Tokio::spawn_result(cx, async move {
            Ok(http.fetch_file_content(&path, None, None).await)
        });

        cx.spawn(async move |this, cx| {
            let outcome = match task.await {
                Ok(res) => res,
                Err(err) => Err(FileApiError::Network(err.to_string())),
            };
            let _ = this.update(cx, |this, cx| {
                match outcome {
                    Ok(content) => {
                        let text = String::from_utf8_lossy(&content.bytes).into_owned();
                        this.file_viewer_modal.apply_html_source(generation, text);
                    }
                    Err(err) => {
                        this.file_viewer_modal.apply_error(generation, err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn close_file_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.file_viewer_modal.open {
            return;
        }
        self.file_viewer_modal.hide_and_drop_webview(cx);
        self.file_viewer_modal.close();

        let other_modal_open = self.settings_modal.open
            || self.new_session_modal.open
            || self.history_modal.open
            || self.server_dialog.open
            || self.update_modal.open
            || self.open_path_modal.open
            || self.terminal_search_open;
        if !other_modal_open {
            if let Some(tab) = self.tabs.get(self.active_tab_idx) {
                if tab.view_mode == TabViewMode::Terminal {
                    tab.focus_active(window, cx);
                    self.pending_focus_terminal = false;
                } else {
                    window.focus(&self.focus_handle, cx);
                }
            }
        }
        cx.notify();
    }

    pub fn mark_file_viewer_path_copied(&mut self, cx: &mut Context<Self>) {
        self.file_viewer_modal.path_copied = true;
        let expected_gen = self.file_viewer_modal.load_generation;
        cx.notify();

        let timer = Tokio::spawn(cx, async {
            tokio::time::sleep(std::time::Duration::from_millis(1600)).await;
        });
        cx.spawn(async move |this, cx| {
            let _ = timer.await;
            let _ = this.update(cx, |this, cx| {
                if this.file_viewer_modal.open
                    && this.file_viewer_modal.load_generation == expected_gen
                {
                    this.file_viewer_modal.path_copied = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn spawn_file_viewer_load(
        &mut self,
        generation: u64,
        req: FileViewerRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(http) = self.servers.get(&req.server_id).and_then(|s| s.http.clone()) else {
            self.file_viewer_modal.apply_error(
                generation,
                FileApiError::Network(
                    self.locale
                        .t("服务器未连接", "Server is not connected")
                        .to_string(),
                ),
            );
            cx.notify();
            return;
        };

        let task = Tokio::spawn_result(cx, async move {
            Ok(load_file_viewer_payload(&http, &req).await)
        });

        cx.spawn(async move |this, cx| {
            let outcome = match task.await {
                Ok(res) => res,
                Err(err) => Err(FileApiError::Network(err.to_string())),
            };
            let _ = this.update(cx, |this, cx| {
                let locale = this.locale;
                match outcome {
                    Ok(payload) => {
                        this.file_viewer_modal
                            .apply_loaded_payload(generation, payload, locale, cx);
                    }
                    Err(err) => {
                        this.file_viewer_modal.apply_error(generation, err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn fetch_inline_markdown_image(&mut self, key: InlineImageKey, cx: &mut Context<Self>) {
        let Some(http) = self.servers.get(&key.server_id).and_then(|s| s.http.clone()) else {
            self.inline_image_cache.borrow_mut().finish(&key, None);
            cx.notify();
            return;
        };

        let src = key.src.clone();
        let base_cwd = key.base_cwd.clone();
        let base_file = key.base_file.clone();
        let task = Tokio::spawn_result(cx, async move {
            Ok(http
                .fetch_file_content(&src, base_cwd.as_deref(), base_file.as_deref())
                .await)
        });

        cx.spawn(async move |this, cx| {
            let outcome = match task.await {
                Ok(res) => res.ok(),
                Err(_) => None,
            };
            let _ = this.update(cx, |this, cx| {
                let decoded = outcome.and_then(|resp| {
                    decode_render_image(&resp.content_type, &key.src, &resp.bytes, cx.svg_renderer())
                });
                this.inline_image_cache.borrow_mut().finish(&key, decoded);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn active_manual_path_server_id(&self, cx: &App) -> String {
        self.tabs
            .get(self.active_tab_idx)
            .map(|tab| tab.active_session_key(cx).0)
            .unwrap_or_else(|| self.active_server_id.clone())
    }

    pub fn can_open_manual_path(&self, cx: &App) -> bool {
        let srv_id = self.active_manual_path_server_id(cx);
        self.servers.get(&srv_id).is_some_and(|conn| {
            matches!(conn.state, WsConnectionState::Connected) && conn.http.is_some()
        })
    }

    pub fn open_manual_path_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (server_id, session_id_opt, view_mode_opt, selection_opt) =
            if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
                tab.sync_active_from_focus(window, cx);
                let (srv_id, sid) = tab.active_session_key(cx);
                let mode = tab.view_mode;
                let selection = if mode == TabViewMode::Terminal {
                    tab.active_terminal.read(cx).selected_text()
                } else {
                    None
                };
                (srv_id, Some(sid), Some(mode), selection)
            } else {
                (self.active_server_id.clone(), None, None, None)
            };

        let Some(conn) = self.servers.get(&server_id) else {
            return;
        };
        if !matches!(conn.state, WsConnectionState::Connected) || conn.http.is_none() {
            return;
        }

        let server_os = conn.server_os.clone();
        let base_cwd = session_id_opt.and_then(|sid| {
            let session_cwd = conn
                .sessions
                .iter()
                .find(|s| s.id == sid)
                .and_then(|s| s.cwd.as_deref());
            let agent_info = chat_agent_for_session(&conn.agent_sessions, sid);
            resolve_manual_open_base_cwd(
                view_mode_opt,
                session_cwd,
                agent_info.as_ref().and_then(|a| a.cwd.as_deref()),
            )
        });
        let prefill =
            prefill_from_terminal_selection(selection_opt.as_deref()).unwrap_or_default();

        self.open_path_modal
            .open_for(server_id, server_os.clone(), base_cwd);
        self.pending_focus_terminal = false;

        let placeholder = self.locale.open_path_placeholder(&server_os);
        let has_prefill = !prefill.is_empty();
        self.open_path_input.update(cx, |state, cx| {
            state.set_placeholder(placeholder, window, cx);
            state.set_value(prefill, window, cx);
            if has_prefill {
                state.select_all(window, cx);
            }
        });
        let fh = self.open_path_input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    pub fn close_open_path_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open_path_modal.open {
            return;
        }
        self.open_path_modal.close();

        let other_modal_open = self.settings_modal.open
            || self.new_session_modal.open
            || self.history_modal.open
            || self.server_dialog.open
            || self.update_modal.open
            || self.file_viewer_modal.open
            || self.terminal_search_open;
        if !other_modal_open {
            if let Some(tab) = self.tabs.get(self.active_tab_idx) {
                if tab.view_mode == TabViewMode::Terminal {
                    tab.focus_active(window, cx);
                    self.pending_focus_terminal = false;
                } else {
                    window.focus(&self.focus_handle, cx);
                }
            }
        }
        cx.notify();
    }

    pub fn paste_into_open_path_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_path_modal.on_input_edited();
        if let Some(text) = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .filter(|s| !s.is_empty())
        {
            let joined = join_soft_wrapped_path_input(&text);
            self.open_path_input.update(cx, |state, cx| {
                state.set_value(joined, window, cx);
            });
        } else {
            self.open_path_modal.error = Some(
                self.locale
                    .open_path_clipboard_empty_message()
                    .to_string(),
            );
        }
        let fh = self.open_path_input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    pub fn handle_open_path_input_paste_action(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
            && text.contains(['\r', '\n'])
        {
            let joined = join_soft_wrapped_path_input(&text);
            self.open_path_modal.on_input_edited();
            self.open_path_input.update(cx, |state, cx| {
                state.replace(joined, window, cx);
            });
            cx.notify();
            return;
        }
        self.open_path_modal.on_input_edited();
        cx.propagate();
    }

    pub fn clear_open_path_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_path_modal.on_input_edited();
        self.open_path_input.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        let fh = self.open_path_input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    pub fn submit_open_path_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rev) = self.open_path_modal.begin_submit() else {
            return;
        };
        let raw_input = self.open_path_input.read(cx).value().to_string();
        let server_id = self.open_path_modal.server_id.clone();
        let server_os = self.open_path_modal.server_os.clone();
        let base_cwd = self.open_path_modal.base_cwd.clone();

        let Some(http) = self.servers.get(&server_id).and_then(|s| s.http.clone()) else {
            let msg = self.locale.file_api_error_message(&FileApiError::Network(
                self.locale
                    .t("服务器未连接", "Server is not connected")
                    .to_string(),
            ));
            self.open_path_modal.finish_submit_error(rev, msg);
            let fh = self.open_path_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
            cx.notify();
            return;
        };

        cx.notify();

        let task = Tokio::spawn_result(cx, async move {
            Ok(
                resolve_manual_open_request(&http, &raw_input, &server_os, base_cwd.as_deref())
                    .await,
            )
        });

        cx.spawn_in(window, async move |this, cx| {
            let outcome = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.open_path_modal.open || this.open_path_modal.revision != rev {
                    return;
                }
                match outcome {
                    Ok(Ok(mut req)) => {
                        this.open_path_modal.finish_submit_success(rev);
                        req.server_id = server_id;
                        this.open_file_viewer(req, window, cx);
                    }
                    Ok(Err(manual_err)) => {
                        let msg = manual_err.localized_message(this.locale);
                        this.open_path_modal.finish_submit_error(rev, msg);
                        let fh = this.open_path_input.read(cx).focus_handle(cx);
                        window.focus(&fh, cx);
                        cx.notify();
                    }
                    Err(join_err) => {
                        let msg = this
                            .locale
                            .file_api_error_message(&FileApiError::Network(join_err.to_string()));
                        this.open_path_modal.finish_submit_error(rev, msg);
                        let fh = this.open_path_input.read(cx).focus_handle(cx);
                        window.focus(&fh, cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn open_history_modal(&mut self, cx: &mut Context<Self>) {
        self.history_modal.open = true;
        self.history_modal.server_id = self.active_server_id.clone();
        self.history_modal.preview_revision = self.history_modal.preview_revision.wrapping_add(1);
        self.history_modal.selected_key = None;
        self.history_modal.preview_loading = false;
        self.history_modal.preview_state = ChatTranscriptState::default();
        self.pending_focus_terminal = true;
        self.refresh_history_list(false, cx);
        cx.notify();
    }

    pub fn refresh_history_list(&mut self, append: bool, cx: &mut Context<Self>) {
        let srv_id = if self.history_modal.server_id.is_empty() {
            self.active_server_id.clone()
        } else {
            self.history_modal.server_id.clone()
        };
        let Some(http) = self.servers.get(&srv_id).and_then(|s| s.http.clone()) else {
            return;
        };
        let query = self
            .history_search_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let agent_filter = self.history_modal.agent_filter.clone().unwrap_or_default();
        let offset = if append {
            self.history_modal.next_offset.unwrap_or(0)
        } else {
            0
        };
        self.history_modal.loading = true;
        self.history_modal.error = None;
        cx.notify();

        let task = Tokio::spawn_result(cx, async move {
            http.fetch_history(&query, &agent_filter, offset, !append)
                .await
        });

        cx.spawn(async move |this, cx| {
            match task.await {
                Ok(resp) => {
                    let _ = this.update(cx, |this, cx| {
                        this.history_modal.loading = false;
                        this.history_modal.agents = resp.agents;
                        this.history_modal.next_offset = resp.next_offset;
                        if append {
                            this.history_modal.entries.extend(resp.sessions);
                        } else {
                            this.history_modal.entries = resp.sessions;
                        }
                        cx.notify();
                    });
                }
                Err(err) => {
                    let _ = this.update(cx, |this, cx| {
                        this.history_modal.loading = false;
                        this.history_modal.error = Some(err.to_string());
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    pub fn select_history_entry(
        &mut self,
        agent_id: String,
        agent_session_id: String,
        cx: &mut Context<Self>,
    ) {
        self.history_modal.preview_revision = self.history_modal.preview_revision.wrapping_add(1);
        let revision = self.history_modal.preview_revision;
        self.history_modal.selected_key = Some((agent_id.clone(), agent_session_id.clone()));
        self.history_modal.preview_loading = true;
        self.history_modal.preview_state = ChatTranscriptState::default();
        cx.notify();

        let srv_id = if self.history_modal.server_id.is_empty() {
            self.active_server_id.clone()
        } else {
            self.history_modal.server_id.clone()
        };
        let Some(http) = self.servers.get(&srv_id).and_then(|s| s.http.clone()) else {
            self.history_modal.preview_loading = false;
            cx.notify();
            return;
        };
        let task = Tokio::spawn_result(cx, async move {
            http.fetch_history_messages(&agent_id, &agent_session_id, None)
                .await
        });

        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                if !this.history_modal.open || this.history_modal.preview_revision != revision {
                    return;
                }
                this.history_modal.preview_loading = false;
                if let Ok(win) = res {
                    let is_transcript = matches!(&win, ChatWindow::Transcript { .. });
                    apply_chat_window(&mut this.history_modal.preview_state, win, false);
                    if is_transcript
                        && !has_user_prompt(&this.history_modal.preview_state.messages)
                        && this.history_modal.preview_state.older_cursor.is_some()
                    {
                        this.start_older_history_loop(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn load_older_history_preview(&mut self, cx: &mut Context<Self>) {
        self.start_older_history_loop(cx);
    }

    pub fn start_older_history_loop(&mut self, cx: &mut Context<Self>) {
        if !self.history_modal.open || self.history_modal.preview_state.older_loading {
            return;
        }
        let Some(cursor) = self
            .history_modal
            .preview_state
            .older_cursor
            .clone()
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        let Some((agent_id, agent_session_id)) = self.history_modal.selected_key.clone() else {
            return;
        };
        let srv_id = if self.history_modal.server_id.is_empty() {
            self.active_server_id.clone()
        } else {
            self.history_modal.server_id.clone()
        };
        let Some(http) = self.servers.get(&srv_id).and_then(|s| s.http.clone()) else {
            return;
        };
        let revision = self.history_modal.preview_revision;
        self.history_modal.preview_state.older_loading = true;
        self.history_modal.preview_state.older_failed = false;
        cx.notify();

        self.spawn_older_loop(
            cursor,
            cx,
            move |before| {
                let http = http.clone();
                let aid = agent_id.clone();
                let asid = agent_session_id.clone();
                async move {
                    match http.fetch_history_messages(&aid, &asid, Some(&before)).await {
                        Ok(win) => win,
                        Err(_) => ChatWindow::Terminal {
                            reason: "unreadable".into(),
                        },
                    }
                }
            },
            move |this, requested_before, win, pages_fetched| {
                if !this.history_modal.open || this.history_modal.preview_revision != revision {
                    return None;
                }
                Some(apply_older_page(
                    &mut this.history_modal.preview_state,
                    requested_before,
                    win,
                    pages_fetched,
                    MAX_AUTO_OLDER_PAGES,
                    true,
                ))
            },
            move |this, failed| {
                if this.history_modal.open && this.history_modal.preview_revision == revision {
                    this.history_modal.preview_state.older_loading = false;
                    if failed {
                        this.history_modal.preview_state.older_failed = true;
                    }
                }
            },
        );
    }

    pub fn open_history_entry(
        &mut self,
        agent_id: String,
        agent_session_id: String,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.history_modal.error = None;
        let srv_id = self.history_modal.server_id.clone();
        let Some(http) = self.servers.get(&srv_id).and_then(|s| s.http.clone()) else {
            return;
        };
        let task = Tokio::spawn_result(cx, async move {
            http.open_history(&agent_id, &agent_session_id).await
        });

        cx.spawn(async move |this, cx| match task.await {
            Ok(resp) => {
                let _ = this.update(cx, |this, cx| {
                    this.history_modal.close();
                    this.history_modal.error = None;
                    if let Some(conn) = this.servers.get_mut(&srv_id) {
                        if !conn.sessions.iter().any(|s| s.id == resp.session.id) {
                            conn.sessions.push(resp.session.clone());
                        }
                    }
                    this.open_session_in_new_tab(&srv_id, resp.session.id, cx);
                    cx.notify();
                });
            }
            Err(err) => {
                let _ = this.update(cx, |this, cx| {
                    this.history_modal.error = Some(err.to_string());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn open_add_server_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.server_dialog.open = true;
        self.server_dialog.editing_id = None;
        self.server_dialog.error = None;
        self.pending_focus_terminal = true;
        self.server_name_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.server_url_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.server_token_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    pub fn save_server_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let name = self.server_name_input.read(cx).value().trim().to_string();
        let raw_url = self.server_url_input.read(cx).value().trim().to_string();
        let raw_token = self.server_token_input.read(cx).value().trim().to_string();

        if raw_url.is_empty() {
            self.server_dialog.error = Some(
                self.locale
                    .t("请输入服务器 URL", "Please enter a server URL")
                    .to_string(),
            );
            cx.notify();
            return;
        }

        let (base_url, parsed_token, host_display) = match parse_access_url(&raw_url) {
            Ok(v) => v,
            Err(err) => {
                self.server_dialog.error = Some(
                    self.locale
                        .t("服务器 URL 格式无效", "Invalid server URL")
                        .to_string(),
                );
                tracing::debug!(error = %err, "invalid access url");
                cx.notify();
                return;
            }
        };
        let token = if !raw_token.is_empty() {
            raw_token
        } else {
            parsed_token.unwrap_or_default()
        };

        let display_name = if name.is_empty() {
            host_display
        } else {
            name
        };

        let id = self.server_dialog.editing_id.clone().unwrap_or_else(|| {
            format!(
                "srv-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(1)
            )
        });

        let profile = ServerProfile {
            id: id.clone(),
            name: display_name,
            base_url,
            token,
            is_embedded: false,
            auto_connect: true,
        };

        self.config.upsert_server(profile.clone());
        let _ = self.config.save();
        self.servers
            .insert(id.clone(), ServerConnection::new(profile));
        self.detach_all_tabs(cx);
        self.active_server_id = id.clone();
        self.server_dialog.error = None;
        self.server_dialog.open = false;
        self.connect_server(&id, cx);
        cx.notify();
    }

    pub fn remove_server(&mut self, server_id: &str, cx: &mut Context<Self>) {
        if server_id == LOCAL_SERVER_ID {
            return;
        }
        let was_active = self.active_server_id == server_id;
        self.disconnect_server(server_id, cx);
        self.servers.remove(server_id);
        self.config.remove_server(server_id);
        let _ = self.config.save();
        if was_active {
            self.select_server(LOCAL_SERVER_ID, cx);
        }
        cx.notify();
    }

    pub fn open_settings_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_modal.open = true;
        self.pending_focus_terminal = true;
        self.settings_modal.autostart_enabled =
            crate::system::autostart::is_enabled().unwrap_or(false);
        self.settings_modal.server_summary = crate::system::configfile::load_server_summary();
        let active_web_title = self
            .local_supervisor
            .as_ref()
            .and_then(|s| s.web_title())
            .or_else(|| self.settings_modal.server_summary.web_title.clone())
            .unwrap_or_default();
        self.embedded_web_title_input.update(cx, |s, cx| {
            s.set_value(active_web_title, window, cx);
        });
        self.settings_modal.local_cloud_account = crate::system::cloud::status_from_local_creds();
        self.settings_modal.mcp_reveal_token = false;
        self.settings_modal.mcp_copied_key = None;
        self.settings_modal.mcp_server_id = None;
        self.settings_modal.mcp_status = crate::client::mcp::McpServerStatus::Loading;
        self.reset_mcp_server_name_input(window, cx);
        self.refresh_pairing_from_supervisor();
        self.refresh_settings_hooks_and_cloud(cx);
        if self.settings_modal.section == super::settings_modal::SettingsSection::Mcp {
            self.refresh_selected_mcp_status(cx);
        }
        cx.notify();
    }

    pub fn default_mcp_server_name(&self, server_id: &str, base_url: &str) -> String {
        let profile_name = self
            .servers
            .get(server_id)
            .map(|conn| conn.profile.name.as_str());
        let status_server = if self.settings_modal.mcp_server_id.as_deref() == Some(server_id) {
            self.settings_modal.mcp_status.server_identity()
        } else {
            None
        };
        let status_name = status_server.and_then(|s| s.name.as_deref());
        let status_hostname = status_server.and_then(|s| s.hostname.as_deref());
        crate::client::mcp::derive_mcp_server_key(
            &[profile_name, status_name, status_hostname],
            base_url,
        )
    }

    pub fn reset_mcp_server_name_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.mcp_server_name_input.read(cx).value().is_empty() {
            self.mcp_server_name_input.update(cx, |s, cx| {
                s.set_value("", window, cx);
            });
        }
        self.settings_modal.mcp_copied_key = None;
    }

    pub fn resolve_mcp_target(&self, requested_id: Option<&str>) -> Option<(String, String, String)> {
        let candidate_id = requested_id.unwrap_or(&self.active_server_id);
        let entry = self
            .servers
            .get_key_value(candidate_id)
            .or_else(|| self.servers.iter().next());
        if let Some((srv_id, conn)) = entry {
            let is_local = srv_id == LOCAL_SERVER_ID || conn.profile.is_embedded;
            if is_local
                && let Some(sup) = self
                    .local_supervisor
                    .as_ref()
                    .filter(|sup| sup.listen_addr().is_some())
            {
                return Some((
                    srv_id.clone(),
                    sup.base_url(),
                    sup.token().to_string(),
                ));
            }
            return Some((
                srv_id.clone(),
                conn.profile.http_base_url(),
                conn.profile.token.clone(),
            ));
        }
        self.local_supervisor
            .as_ref()
            .filter(|sup| sup.listen_addr().is_some())
            .map(|sup| {
                (
                    LOCAL_SERVER_ID.to_string(),
                    sup.base_url(),
                    sup.token().to_string(),
                )
            })
    }

    pub fn refresh_selected_mcp_status(&mut self, cx: &mut Context<Self>) {
        let Some((server_id, base_url, token)) =
            self.resolve_mcp_target(self.settings_modal.mcp_server_id.as_deref())
        else {
            self.settings_modal.mcp_status = crate::client::mcp::McpServerStatus::Error(
                self.locale
                    .t("没有可用的服务器配置", "No server profile configured")
                    .to_string(),
            );
            cx.notify();
            return;
        };
        self.settings_modal.mcp_server_id = Some(server_id.clone());
        self.refresh_mcp_status(server_id, base_url, token, cx);
    }

    pub fn refresh_mcp_status(
        &mut self,
        server_id: String,
        base_url: String,
        token: String,
        cx: &mut Context<Self>,
    ) {
        self.mcp_status_generation = self.mcp_status_generation.wrapping_add(1);
        let req_gen = self.mcp_status_generation;
        self.settings_modal.mcp_status = crate::client::mcp::McpServerStatus::Loading;
        cx.notify();

        let (_, api_base_url) = crate::client::mcp::derive_mcp_urls(&base_url);
        let http = GateHttpClient::new(api_base_url, token);
        let task = Tokio::spawn_result(cx, async move { Ok(http.fetch_mcp_status().await) });

        cx.spawn(async move |this, cx| {
            if let Ok(status) = task.await {
                let _ = this.update(cx, |this, cx| {
                    let current_selected_id = this
                        .settings_modal
                        .mcp_server_id
                        .as_deref()
                        .unwrap_or(&this.active_server_id);
                    if crate::client::mcp::should_apply_status_response(
                        current_selected_id,
                        &server_id,
                    ) && this.mcp_status_generation == req_gen
                    {
                        this.settings_modal.mcp_status = status;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub fn mark_mcp_copied(&mut self, key: &'static str, cx: &mut Context<Self>) {
        self.settings_modal.mcp_copied_key = Some(key.to_string());
        cx.notify();

        let expected = key.to_string();
        let timer = Tokio::spawn(cx, async {
            tokio::time::sleep(std::time::Duration::from_millis(1600)).await;
        });
        cx.spawn(async move |this, cx| {
            let _ = timer.await;
            let _ = this.update(cx, |this, cx| {
                if this.settings_modal.mcp_copied_key.as_deref() == Some(expected.as_str()) {
                    this.settings_modal.mcp_copied_key = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn refresh_settings_hooks_and_cloud(&mut self, cx: &mut Context<Self>) {
        self.settings_modal.local_cloud_account = crate::system::cloud::status_from_local_creds();
        let Some(http) = self
            .servers
            .get(&self.active_server_id)
            .and_then(|s| s.http.clone())
        else {
            return;
        };
        self.settings_modal.hooks_loading = true;
        let task = Tokio::spawn_result(cx, async move {
            let hooks = http.fetch_agents_status().await.unwrap_or_default();
            let cloud = http.fetch_cloud_status().await.ok();
            Ok((hooks, cloud))
        });

        cx.spawn(async move |this, cx| {
            if let Ok((hooks, cloud)) = task.await {
                let _ = this.update(cx, |this, cx| {
                    this.settings_modal.hooks_loading = false;
                    this.settings_modal.agent_hooks = hooks;
                    this.settings_modal.cloud_status = cloud;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn manage_agent_hook(
        &mut self,
        agent_id: String,
        action: &'static str,
        cx: &mut Context<Self>,
    ) {
        let Some(http) = self
            .servers
            .get(&self.active_server_id)
            .and_then(|s| s.http.clone())
        else {
            return;
        };
        let task = Tokio::spawn_result(cx, async move {
            http.mutate_agent_hook(&agent_id, action).await
        });

        cx.spawn(async move |this, cx| {
            match task.await {
                Ok(()) => {
                    let _ = this.update(cx, |this, cx| {
                        this.settings_modal.hooks_message = Some(
                            this.locale
                                .t("钩子操作已生效", "Hook operation succeeded")
                                .to_string(),
                        );
                        this.refresh_settings_hooks_and_cloud(cx);
                        cx.notify();
                    });
                }
                Err(err) => {
                    let _ = this.update(cx, |this, cx| {
                        this.settings_modal.hooks_message = Some(err.to_string());
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    pub fn update_palette(&mut self, palette: TerminalPaletteId, cx: &mut Context<Self>) {
        self.config.palette = palette;
        let _ = self.config.save();
        apply_palette(palette, cx);
        let colors = Some(TerminalPalette::get(palette).to_term_colors());
        for ((srv_id, channel), view) in &self.channel_views {
            let (cols, rows) = view.read(cx).dimensions();
            if let Some(conn) = self.servers.get(srv_id) {
                if let Some(tx) = &conn.cmd_tx {
                    let _ = tx.send(WsCommand::Resize {
                        channel: *channel,
                        cols,
                        rows,
                        colors: colors.clone(),
                    });
                }
            }
            view.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    pub fn update_language(&mut self, lang: LanguagePref, cx: &mut Context<Self>) {
        self.config.language = lang;
        self.locale = lang.resolve();
        let _ = self.config.save();
        if let Some(tray) = &mut self.system_tray {
            tray.set_language(self.locale);
        }
        self.refresh_tray_status();
        cx.notify();
    }

    pub fn update_language_with_window(
        &mut self,
        lang: LanguagePref,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_language(lang, cx);
        let placeholder = self
            .locale
            .open_path_placeholder(&self.open_path_modal.server_os);
        self.open_path_input.update(cx, |state, cx| {
            state.set_placeholder(placeholder, window, cx);
        });
    }

    pub fn toggle_close_to_tray(&mut self, cx: &mut Context<Self>) {
        self.config.close_to_tray = !self.config.close_to_tray;
        let _ = self.config.save();
        cx.notify();
    }

    pub fn toggle_autostart(&mut self, cx: &mut Context<Self>) {
        let next = !self.settings_modal.autostart_enabled;
        match crate::system::autostart::set(next) {
            Ok(()) => {
                self.settings_modal.autostart_enabled =
                    crate::system::autostart::is_enabled().unwrap_or(next);
                self.settings_modal.autostart_message = Some((
                    true,
                    self.locale
                        .t("开机自启设置已更新", "Start at login updated")
                        .to_string(),
                ));
            }
            Err(err) => {
                self.settings_modal.autostart_message = Some((
                    false,
                    format!(
                        "{}: {err:#}",
                        self.locale
                            .t("设置开机自启失败", "Failed to update start at login")
                    ),
                ));
            }
        }
        cx.notify();
    }

    pub fn open_server_config_file(&mut self, cx: &mut Context<Self>) {
        let Ok(path) = crate::system::configfile::default_path() else {
            return;
        };
        if !path.exists() {
            if let Ok(addr) = self
                .config
                .embedded_listen
                .trim()
                .parse::<std::net::SocketAddr>()
            {
                let _ = crate::system::configfile::save_shared_server_config(
                    &path,
                    addr,
                    Some(&self.config.embedded_token),
                    self.settings_modal.server_summary.web_title.as_deref(),
                    self.config.language,
                );
            }
        }
        if let Err(err) = open::that(&path) {
            self.settings_modal.local_server_message = Some((
                false,
                format!(
                    "{}: {err}",
                    self.locale
                        .t("无法打开配置文件", "Could not open config.toml")
                ),
            ));
            cx.notify();
        }
    }

    pub fn open_log_file(&self) {
        if let Ok(log) = crate::system::logs::log_path() {
            let target = if log.exists() {
                log
            } else {
                log.parent().map(|p| p.to_path_buf()).unwrap_or(log)
            };
            let _ = open::that(target);
        }
    }

    pub fn refresh_pairing_addresses(&mut self, cx: &mut Context<Self>) {
        self.refresh_pairing_from_supervisor();
        cx.notify();
    }

    pub fn select_pairing_ip(&mut self, ip: std::net::IpAddr, cx: &mut Context<Self>) {
        self.settings_modal.pairing.select_ip(ip);
        cx.notify();
    }

    pub fn set_embedded_host_preset(
        &mut self,
        host: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cur = self
            .embedded_listen_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let (_, port) = crate::config::split_listen_host_port(&cur);
        let port = if port == 0 { 17683 } else { port };
        let next = format!("{host}:{port}");
        self.embedded_listen_input.update(cx, |s, cx| {
            s.set_value(next, window, cx);
        });
        cx.notify();
    }

    pub fn regenerate_embedded_token_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let new_tok = crate::config::generate_random_token();
        self.embedded_token_input.update(cx, |s, cx| {
            s.set_value(new_tok, window, cx);
        });
        self.settings_modal.local_server_message = Some((
            true,
            self.locale
                .t(
                    "已生成新令牌，点击“保存并应用”生效",
                    "Generated new token — click Save & Apply to activate",
                )
                .to_string(),
        ));
        cx.notify();
    }

    pub fn switch_embedded_to_all_interfaces(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_embedded_host_preset("0.0.0.0", window, cx);
        self.save_and_restart_embedded_server_with_window(window, cx);
    }

    pub fn apply_font_family_from_input(&mut self, cx: &mut Context<Self>) {
        let val = self.font_family_input.read(cx).value().trim().to_string();
        if val.is_empty() {
            return;
        }
        self.config.font_family = val;
        let _ = self.config.save();
        self.sync_font_settings_to_views(cx);
    }

    pub fn adjust_font_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.config.font_size = (self.config.font_size + delta).clamp(10.0, 32.0);
        let _ = self.config.save();
        self.sync_font_settings_to_views(cx);
    }

    pub fn adjust_line_height(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.config.line_height = (self.config.line_height + delta).clamp(1.0, 2.0);
        let _ = self.config.save();
        self.sync_font_settings_to_views(cx);
    }

    fn sync_font_settings_to_views(&mut self, cx: &mut Context<Self>) {
        let family = self.config.font_family.clone();
        let size = self.config.font_size;
        let lh = self.config.line_height;
        for view in self.channel_views.values() {
            let fam = family.clone();
            view.update(cx, |v, cx| {
                v.set_font(fam, size, lh, cx);
            });
        }
        cx.notify();
    }

    pub fn toggle_embedded_server(&mut self, cx: &mut Context<Self>) {
        self.config.start_embedded_server = !self.config.start_embedded_server;
        let _ = self.config.save();
        if self.config.start_embedded_server {
            self.start_embedded_server_async(cx);
        } else {
            self.disconnect_server(LOCAL_SERVER_ID, cx);
            if let Some(mut sup) = self.local_supervisor.take() {
                sup.shutdown_all();
            }
            self.refresh_tray_status();
        }
        cx.notify();
    }

    pub fn save_and_restart_embedded_server(&mut self, cx: &mut Context<Self>) {
        let listen = self
            .embedded_listen_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if !listen.is_empty() {
            self.config.embedded_listen = listen;
            let _ = self.config.save();
        }
        self.disconnect_server(LOCAL_SERVER_ID, cx);
        if self.config.start_embedded_server {
            self.start_embedded_server_async(cx);
        }
    }

    pub fn save_and_restart_embedded_server_with_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let listen = self
            .embedded_listen_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let raw_token = self
            .embedded_token_input
            .read(cx)
            .value()
            .trim()
            .to_string();

        let (host, port) = crate::config::split_listen_host_port(&listen);
        let normalized_listen = format!("{host}:{port}");
        let Ok(listen_sock) = normalized_listen.parse::<std::net::SocketAddr>() else {
            self.settings_modal.local_server_message = Some((
                false,
                self.locale
                    .t(
                        "监听地址必须是合法的 IP:端口（如 127.0.0.1:17683 或 0.0.0.0:17683）",
                        "Listen address must be a valid IP:Port (e.g. 127.0.0.1:17683 or 0.0.0.0:17683)",
                    )
                    .to_string(),
            ));
            cx.notify();
            return;
        };
        if port == 0 {
            self.settings_modal.local_server_message = Some((
                false,
                self.locale
                    .t("端口必须是 1..=65535 之间的整数", "Port must be in 1..=65535")
                    .to_string(),
            ));
            cx.notify();
            return;
        }
        let token = if raw_token.is_empty() {
            let new_token = crate::config::generate_random_token();
            self.embedded_token_input.update(cx, |s, cx| {
                s.set_value(new_token.clone(), window, cx);
            });
            new_token
        } else if raw_token.chars().count() < 6 {
            self.settings_modal.local_server_message = Some((
                false,
                self.locale
                    .t(
                        "访问令牌至少需要 6 个字符",
                        "Access token must be at least 6 characters",
                    )
                    .to_string(),
            ));
            cx.notify();
            return;
        } else {
            raw_token
        };

        let raw_web_title = self.embedded_web_title_input.read(cx).value().to_string();
        let normalized_title = gateterm_server::config::normalize_web_title(Some(raw_web_title));

        self.config.embedded_listen = normalized_listen.clone();
        self.config.embedded_token = token.clone();
        self.embedded_listen_input.update(cx, |s, cx| {
            s.set_value(normalized_listen, window, cx);
        });
        self.embedded_web_title_input.update(cx, |s, cx| {
            s.set_value(normalized_title.clone().unwrap_or_default(), window, cx);
        });
        self.settings_modal.server_summary.web_title = normalized_title.clone();
        if let Some(sup) = &self.local_supervisor {
            sup.set_web_title(normalized_title.clone());
        }
        let _ = self.config.save();
        if let Ok(path) = crate::system::configfile::default_path() {
            let _ = crate::system::configfile::save_shared_server_config(
                &path,
                listen_sock,
                Some(&token),
                normalized_title.as_deref(),
                self.config.language,
            );
        }

        self.settings_modal.local_server_message = Some((
            true,
            self.locale
                .t(
                    "已保存并热重载内置服务器（现有终端会话保持不断开）",
                    "Saved and hot-rebound embedded server (existing sessions preserved)",
                )
                .to_string(),
        ));

        self.disconnect_server(LOCAL_SERVER_ID, cx);
        if self.config.start_embedded_server {
            self.start_embedded_server_async(cx);
        } else {
            self.refresh_pairing_from_supervisor();
            self.refresh_tray_status();
        }
        cx.notify();
    }

    pub fn start_cloud_action(
        &mut self,
        action: crate::system::cloud::CloudAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::system::cloud::{CloudAction, prepare_cloud_job, run_cloud_job};

        if matches!(action, CloudAction::CancelLogin) {
            if let Some(abort) = self.cloud_abort.take() {
                abort.abort();
            }
            self.cloud_generation = self.cloud_generation.wrapping_add(1);
            self.settings_modal.cloud_busy = false;
            self.settings_modal.cloud_message = Some((
                true,
                self.locale
                    .t("已取消浏览器登录", "Browser sign-in cancelled")
                    .to_string(),
            ));
            cx.notify();
            return;
        }

        if self.settings_modal.cloud_busy {
            return;
        }

        let region = self.settings_modal.cloud_region;
        let password = self.cloud_password_input.read(cx).value().to_string();
        let code = self.cloud_code_input.read(cx).value().trim().to_string();
        let confirm_delete = self.settings_modal.cloud_confirm_delete;

        let job = match prepare_cloud_job(
            region,
            &password,
            &code,
            confirm_delete,
            &self.settings_modal.local_cloud_account,
            action,
            self.locale,
        ) {
            Ok(j) => j,
            Err(msg) => {
                self.settings_modal.cloud_message = Some((false, msg));
                cx.notify();
                return;
            }
        };

        let Some(creds_path) = gateterm_cloud_client::credentials::default_path() else {
            self.settings_modal.cloud_message = Some((
                false,
                self.locale
                    .t("无法定位凭据文件目录", "Cannot locate credentials directory")
                    .to_string(),
            ));
            cx.notify();
            return;
        };

        let locale = self.locale;
        let is_browser_signin = matches!(action, CloudAction::Login);
        let is_delete_confirm = matches!(action, CloudAction::DeleteAccount);

        self.settings_modal.cloud_busy = true;
        self.settings_modal.cloud_message = Some((
            true,
            if is_browser_signin {
                locale
                    .t(
                        "已打开浏览器，请在网页中完成登录或注册…",
                        "Browser opened — complete sign-in in your browser...",
                    )
                    .to_string()
            } else {
                locale.t("正在请求云服务…", "Contacting cloud...").to_string()
            },
        ));
        cx.notify();

        self.cloud_generation = self.cloud_generation.wrapping_add(1);
        let my_gen = self.cloud_generation;

        let handle = Tokio::handle(cx);
        let join_handle =
            handle.spawn(async move { run_cloud_job(job, creds_path, locale).await });
        self.cloud_abort = Some(join_handle.abort_handle());

        let cloud_pw_input = self.cloud_password_input.clone();
        let cloud_code_input = self.cloud_code_input.clone();
        let _ = window;

        cx.spawn(async move |this, cx| {
            let outcome = match join_handle.await {
                Ok(res) => res,
                Err(_) => return,
            };
            let _ = this.update(cx, |this, cx| {
                if this.cloud_generation != my_gen {
                    return;
                }
                this.cloud_abort = None;
                this.settings_modal.cloud_busy = false;
                match outcome {
                    Ok(notice) => {
                        this.settings_modal.local_cloud_account =
                            crate::system::cloud::status_from_local_creds();
                        this.settings_modal.cloud_message = Some((true, notice));
                        if is_delete_confirm {
                            this.settings_modal.cloud_delete_expanded = false;
                            this.settings_modal.cloud_confirm_delete = false;
                            let _ = cloud_pw_input;
                            let _ = cloud_code_input;
                        }
                        this.refresh_settings_hooks_and_cloud(cx);
                    }
                    Err(err) => {
                        this.settings_modal.cloud_message = Some((false, err));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[inline(never)]
    fn render_title_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let locale = self.locale;
        let active_tab = self.tabs.get(self.active_tab_idx);
        let is_chat_mode = active_tab.is_some_and(|t| t.view_mode == TabViewMode::Chat);
        let is_zoomed = active_tab.is_some_and(|t| t.zoomed_terminal.is_some());
        let has_splits = active_tab.is_some_and(|t| t.root.terminals().len() > 1);
        let sidebar_collapsed = self.sidebar_collapsed;
        let search_open = self.terminal_search_open;
        let can_open_path = self.can_open_manual_path(cx);
        let open_path_active = self.open_path_modal.open;

        let conn = self.servers.get(&self.active_server_id);
        let dot_color = match conn.map(|c| &c.state) {
            Some(WsConnectionState::Connected) => cx.theme().success,
            Some(WsConnectionState::Connecting | WsConnectionState::Reconnecting) => {
                cx.theme().warning
            }
            Some(WsConnectionState::Error(_)) => cx.theme().danger,
            _ => cx.theme().muted_foreground,
        };
        let srv_name: SharedString = conn
            .map(|c| self.server_display_name(c))
            .unwrap_or_else(|| "Gateterm".to_string())
            .into();

        let active_session_title: SharedString = active_tab
            .map(|t| t.title(cx))
            .unwrap_or_else(|| "Gateterm".to_string())
            .into();

        let srv_split_h = self.active_server_id.clone();
        let srv_split_v = self.active_server_id.clone();

        TitleBar::new()
            .child(
                h_flex()
                    .w_full()
                    .h_full()
                    .items_center()
                    .justify_between()
                    .pr_2()
                    .child(
                        // Left: Sidebar toggle button (outside drag region)
                        div()
                            .id("titlebar-left-actions")
                            .occlude()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .child(
                                Button::new("titlebar-toggle-sidebar")
                                    .xsmall()
                                    .with_variant(if sidebar_collapsed {
                                        ButtonVariant::Secondary
                                    } else {
                                        ButtonVariant::Ghost
                                    })
                                    .icon(if sidebar_collapsed {
                                        GatetermIcon::SidebarShow
                                    } else {
                                        GatetermIcon::SidebarHide
                                    })
                                    .tooltip(locale.t(
                                        "切换侧边栏 (Ctrl+Shift+B)",
                                        "Toggle Sidebar (Ctrl+Shift+B)",
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sidebar_collapsed = !this.sidebar_collapsed;
                                        this.pending_focus_terminal = true;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        // Middle: Dedicated window drag area (never overlaps interactive buttons)
                        h_flex()
                            .id("titlebar-drag-area")
                            .flex_1()
                            .h_full()
                            .min_w(px(32.0))
                            .items_center()
                            .gap_1p5()
                            .px_2()
                            .window_control_area(gpui::WindowControlArea::Drag)
                            .child(div().h(px(14.0)).w(px(1.0)).bg(cx.theme().border))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .px_1p5()
                                    .child(div().size(px(7.0)).rounded(px(3.5)).bg(dot_color))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(srv_name),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child("/"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().foreground)
                                            .child(active_session_title),
                                    ),
                            ),
                    )
                    .child(
                        // Right (before OS window controls): Terminal/Pane actions only (no duplication with sidebar)
                        h_flex()
                            .id("titlebar-right-actions")
                            .occlude()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("titlebar-terminal-search")
                                    .xsmall()
                                    .with_variant(if search_open {
                                        ButtonVariant::Primary
                                    } else {
                                        ButtonVariant::Ghost
                                    })
                                    .icon(IconName::Search)
                                    .tooltip(locale.t(
                                        "终端内搜索 (Ctrl+Shift+F)",
                                        "Search in Terminal (Ctrl+Shift+F)",
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_terminal_search(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("titlebar-split-h")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::PanelRight)
                                    .tooltip(locale.t(
                                        "左右均分分屏 (Ctrl+Shift+D)",
                                        "Split Right Equally (Ctrl+Shift+D)",
                                    ))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.create_new_session(
                                            &srv_split_h,
                                            None,
                                            None,
                                            None,
                                            Some(SplitAxis::Horizontal),
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("titlebar-split-v")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::PanelBottom)
                                    .tooltip(locale.t(
                                        "上下均分分屏 (Ctrl+Shift+E)",
                                        "Split Down Equally (Ctrl+Shift+E)",
                                    ))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.create_new_session(
                                            &srv_split_v,
                                            None,
                                            None,
                                            None,
                                            Some(SplitAxis::Vertical),
                                            cx,
                                        );
                                    })),
                            )
                            .children((has_splits || is_zoomed).then(|| {
                                Button::new("titlebar-zoom-pane")
                                    .xsmall()
                                    .with_variant(if is_zoomed {
                                        ButtonVariant::Primary
                                    } else {
                                        ButtonVariant::Ghost
                                    })
                                    .icon(if is_zoomed {
                                        IconName::Minimize
                                    } else {
                                        IconName::Maximize
                                    })
                                    .tooltip(locale.t(
                                        "最大化/还原当前分屏窗格 (Ctrl+Shift+Z)",
                                        "Zoom / Unzoom Active Split Pane (Ctrl+Shift+Z)",
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(tab) = this.tabs.get_mut(this.active_tab_idx) {
                                            tab.toggle_zoom();
                                            this.pending_focus_terminal = true;
                                            cx.notify();
                                        }
                                    }))
                            }))
                            .child(
                                Button::new("titlebar-toggle-chat")
                                    .xsmall()
                                    .with_variant(if is_chat_mode {
                                        ButtonVariant::Primary
                                    } else {
                                        ButtonVariant::Ghost
                                    })
                                    .icon(if is_chat_mode {
                                        GatetermIcon::Terminal
                                    } else {
                                        GatetermIcon::Chat
                                    })
                                    .tooltip(if is_chat_mode {
                                        locale.t(
                                            "切回终端视图 (Ctrl+Shift+M)",
                                            "Switch to Terminal View (Ctrl+Shift+M)",
                                        )
                                    } else {
                                        locale.t(
                                            "切换 Agent 对话视图 (Ctrl+Shift+M)",
                                            "Switch to Agent Chat View (Ctrl+Shift+M)",
                                        )
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let next_mode = if is_chat_mode {
                                            TabViewMode::Terminal
                                        } else {
                                            TabViewMode::Chat
                                        };
                                        this.set_active_tab_view_mode(next_mode, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("titlebar-open-path")
                                    .xsmall()
                                    .with_variant(if open_path_active {
                                        ButtonVariant::Primary
                                    } else {
                                        ButtonVariant::Ghost
                                    })
                                    .icon(IconName::FolderOpen)
                                    .disabled(!can_open_path)
                                    .tooltip(locale.open_path_tooltip())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_manual_path_modal(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("titlebar-settings")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Settings)
                                    .tooltip(locale.t("设置", "Settings"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_settings_modal(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_terminal_search_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.terminal_search_open {
            return None;
        }
        let locale = self.locale;
        let match_info: SharedString = self
            .tabs
            .get(self.active_tab_idx)
            .map(|t| {
                let v = t.active_terminal.read(cx);
                let total = v.search_matches.len();
                if total == 0 {
                    "0/0".to_string()
                } else {
                    let cur = v.search_current_idx.map(|i| i + 1).unwrap_or(1);
                    format!("{cur}/{total}")
                }
            })
            .unwrap_or_else(|| "0/0".to_string())
            .into();

        Some(
            h_flex()
                .id("terminal-floating-search-bar")
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .absolute()
                .top(px(8.0))
                .right(px(14.0))
                .h(px(34.0))
                .px_2()
                .gap_1p5()
                .items_center()
                .rounded(px(6.0))
                .bg(cx.theme().popover)
                .border_1()
                .border_color(cx.theme().border)
                .shadow_md()
                .child(
                    div().w(px(200.0)).child(
                        Input::new(&self.terminal_search_input)
                            .xsmall()
                            .prefix(
                                Icon::new(IconName::Search)
                                    .xsmall()
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .cleanable(true),
                    ),
                )
                .child(
                    div()
                        .min_w(px(36.0))
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(match_info),
                )
                .child(
                    Button::new("term-search-prev")
                        .xsmall()
                        .ghost()
                        .icon(IconName::ChevronUp)
                        .tooltip(locale.t("上一个匹配 (Shift+Enter)", "Previous Match (Shift+Enter)"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(tab) = this.tabs.get(this.active_tab_idx) {
                                let view = tab.active_terminal.clone();
                                view.update(cx, |v, cx| v.step_search_match(false, cx));
                            }
                        })),
                )
                .child(
                    Button::new("term-search-next")
                        .xsmall()
                        .ghost()
                        .icon(IconName::ChevronDown)
                        .tooltip(locale.t("下一个匹配 (Enter)", "Next Match (Enter)"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(tab) = this.tabs.get(this.active_tab_idx) {
                                let view = tab.active_terminal.clone();
                                view.update(cx, |v, cx| v.step_search_match(true, cx));
                            }
                        })),
                )
                .child(
                    Button::new("term-search-close")
                        .xsmall()
                        .ghost()
                        .icon(IconName::Close)
                        .tooltip(locale.t("关闭搜索", "Close Search"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_terminal_search(window, cx);
                        })),
                )
                .into_any_element(),
        )
    }

    fn server_display_name(&self, conn: &ServerConnection) -> String {
        if conn.profile.is_embedded {
            self.local_supervisor
                .as_ref()
                .and_then(|s| s.web_title())
                .or_else(|| self.settings_modal.server_summary.web_title.clone())
                .unwrap_or_else(|| conn.profile.name.clone())
        } else {
            conn.profile.name.clone()
        }
    }

    #[inline(never)]
    fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let locale = self.locale;
        let mut srv_section = v_flex().w_full().gap_1();

        for (srv_id, conn) in &self.servers {
            let is_active = srv_id == &self.active_server_id;
            let srv_select = srv_id.clone();
            let srv_reconnect = srv_id.clone();
            let srv_remove = srv_id.clone();
            let is_local = conn.profile.is_embedded;

            let dot_color = match &conn.state {
                WsConnectionState::Connected => cx.theme().success,
                WsConnectionState::Connecting | WsConnectionState::Reconnecting => {
                    cx.theme().warning
                }
                WsConnectionState::Disconnected => cx.theme().muted_foreground,
                WsConnectionState::Error(_) => cx.theme().danger,
            };

            let row = h_flex()
                .id(SharedString::from(format!("srv-row-{srv_id}")))
                .w_full()
                .px_2()
                .py_1p5()
                .rounded(px(6.0))
                .items_center()
                .justify_between()
                .cursor_pointer()
                .bg(if is_active {
                    cx.theme().primary.opacity(0.16)
                } else {
                    cx.theme().transparent
                })
                .hover(|s| s.bg(cx.theme().secondary))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_server(&srv_select, cx);
                }))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w(px(0.0))
                        .items_center()
                        .gap_2()
                        .child(div().size(px(7.0)).rounded(px(3.5)).bg(dot_color))
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .text_xs()
                                .font_weight(if is_active {
                                    gpui::FontWeight::SEMIBOLD
                                } else {
                                    gpui::FontWeight::NORMAL
                                })
                                .text_color(cx.theme().foreground)
                                .child(SharedString::from(self.server_display_name(conn))),
                        ),
                )
                .child({
                    let show_reconnect = !matches!(conn.state, WsConnectionState::Connected);
                    h_flex()
                        .items_center()
                        .gap_0p5()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .children(show_reconnect.then(|| {
                            Button::new(SharedString::from(format!("srv-rc-{srv_id}")))
                                .xsmall()
                                .ghost()
                                .icon(IconName::Redo)
                                .tooltip(locale.t("重连服务器", "Reconnect Server"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.connect_server(&srv_reconnect, cx);
                                }))
                        }))
                        .children((!is_local).then(|| {
                            Button::new(SharedString::from(format!("srv-del-{srv_id}")))
                                .xsmall()
                                .ghost()
                                .icon(IconName::Delete)
                                .tooltip(locale.t("移除服务器", "Remove Server"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.remove_server(&srv_remove, cx);
                                }))
                        }))
                });

            srv_section = srv_section.child(row);
        }

        let active_conn = self.servers.get(&self.active_server_id);
        let active_srv_id = self.active_server_id.clone();

        // Sessions list for active server (styled like clients/web `.srow` + tty7 sidebar cards)
        let mut session_list = v_flex().w_full().gap_1();
        if let Some(conn) = active_conn {
            let active_session_key = self
                .tabs
                .get(self.active_tab_idx)
                .map(|t| t.active_session_key(cx));
            let active_tab_terms = self
                .tabs
                .get(self.active_tab_idx)
                .map(|t| t.root.terminals())
                .unwrap_or_default();

            for sess in &conn.sessions {
                let is_current =
                    active_session_key.as_ref() == Some(&(active_srv_id.clone(), sess.id));
                let is_in_split = active_tab_terms.iter().any(|v| {
                    let term = v.read(cx);
                    term.server_id == active_srv_id && term.session_id == sess.id
                });

                let srv_click = active_srv_id.clone();
                let srv_kill = active_srv_id.clone();
                let srv_ren = active_srv_id.clone();
                let sid = sess.id;
                let sname = sess.name.clone();

                let active_agent = best_agent_for_session(&conn.agent_sessions, sid);
                let leading_icon: AnyElement = if let Some(ref ag) = active_agent {
                    super::icons::render_agent_brand_icon(&ag.agent_id, cx)
                } else {
                    div()
                        .w(px(18.0))
                        .h(px(18.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(GatetermIcon::Terminal)
                                .small()
                                .text_color(if is_current {
                                    cx.theme().primary
                                } else {
                                    cx.theme().muted_foreground
                                }),
                        )
                        .into_any_element()
                };

                let progress_bar: Option<(u8, gpui::Hsla)> = active_agent.as_ref().and_then(|ag| {
                    let p = display_progress(ag)?;
                    let accent = match ag.state {
                        AgentState::Working => gpui::Hsla::from(gpui::rgb(0x4EA1FF)),
                        AgentState::Thinking => gpui::Hsla::from(gpui::rgb(0x9A8CFF)),
                        AgentState::Waiting => gpui::Hsla::from(gpui::rgb(0xFFB020)),
                        AgentState::Error => gpui::Hsla::from(gpui::rgb(0xFF6B6B)),
                        AgentState::Idle | AgentState::Done => return None,
                    };
                    Some((p, accent))
                });

                let status_line: Option<AnyElement> = active_agent.as_ref().map(|ag| {
                    let unread_done = is_unread_done(ag);
                    let (base_label, tag_bg, tag_border, tag_fg) = if unread_done {
                        let col = cx.theme().success;
                        (
                            locale.t("已完成", "Done"),
                            col.opacity(0.16),
                            col.opacity(0.42),
                            col,
                        )
                    } else {
                        match ag.state {
                            AgentState::Waiting => (
                                if ag.pending.as_deref().is_some_and(|p| !p.is_empty()) {
                                    locale.t("等待确认", "Waiting")
                                } else {
                                    locale.t("在终端等待", "Waiting in terminal")
                                },
                                gpui::Hsla::from(gpui::rgb(0xFFB020)),
                                gpui::Hsla::from(gpui::rgb(0xFFB020)),
                                gpui::Hsla::from(gpui::rgb(0x241A00)),
                            ),
                            AgentState::Error => (
                                locale.t("出错", "Error"),
                                gpui::Hsla::from(gpui::rgb(0xFF6B6B)),
                                gpui::Hsla::from(gpui::rgb(0xFF6B6B)),
                                gpui::Hsla::from(gpui::rgb(0x2A0000)),
                            ),
                            AgentState::Working => {
                                let col = gpui::Hsla::from(gpui::rgb(0x4EA1FF));
                                (
                                    locale.t("工作中", "Working"),
                                    col.opacity(0.20),
                                    col.opacity(0.45),
                                    col,
                                )
                            }
                            AgentState::Thinking => {
                                let col = gpui::Hsla::from(gpui::rgb(0x9A8CFF));
                                (
                                    locale.t("思考中", "Thinking"),
                                    col.opacity(0.20),
                                    col.opacity(0.45),
                                    col,
                                )
                            }
                            AgentState::Idle | AgentState::Done => (
                                locale.t("空闲", "Idle"),
                                cx.theme().muted_foreground.opacity(0.14),
                                cx.theme().border,
                                cx.theme().muted_foreground,
                            ),
                        }
                    };
                    let tag_text: SharedString = match display_progress(ag) {
                        Some(p) => SharedString::from(format!("{base_label} {p}%")),
                        None => SharedString::from(base_label),
                    };
                    let pill = h_flex()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .bg(tag_bg)
                        .border_1()
                        .border_color(tag_border)
                        .text_size(px(10.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(tag_fg)
                        .children(unread_done.then(|| {
                            div()
                                .size(px(5.0))
                                .rounded(px(2.5))
                                .flex_shrink_0()
                                .bg(tag_fg)
                        }))
                        .child(tag_text);

                    let detail_text: Option<SharedString> =
                        classify_agent_detail(ag.detail.as_deref()).map(|d| match d {
                            AgentDetailText::Notice(AgentNoticeKind::Permission) => {
                                SharedString::from(locale.t("在等授权", "wants approval"))
                            }
                            AgentDetailText::Notice(AgentNoticeKind::Idle) => SharedString::from(
                                locale.t("闲着等你说话", "idle, waiting on you"),
                            ),
                            AgentDetailText::Notice(AgentNoticeKind::Input) => {
                                SharedString::from(locale.t("需要你的输入", "needs your input"))
                            }
                            AgentDetailText::Notice(AgentNoticeKind::Choice) => {
                                SharedString::from(locale.t("在等你选择", "waiting for a choice"))
                            }
                            AgentDetailText::Raw(s) => SharedString::from(s.to_string()),
                        });

                    h_flex()
                        .pl_6()
                        .pt(px(2.0))
                        .gap_1p5()
                        .items_center()
                        .min_w(px(0.0))
                        .child(pill)
                        .children(detail_text.map(|dt| {
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(cx.theme().muted_foreground)
                                .child(dt)
                        }))
                        .into_any_element()
                });

                let is_renaming =
                    self.renaming_session.as_ref() == Some(&(active_srv_id.clone(), sid));

                let meta_sub: Option<SharedString> = sess
                    .cwd
                    .as_deref()
                    .map(format_short_cwd)
                    .filter(|s| !s.is_empty())
                    .map(SharedString::from);

                let item = if is_renaming {
                    h_flex()
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .gap_1()
                        .items_center()
                        .rounded(px(6.0))
                        .bg(cx.theme().secondary)
                        .child(div().flex_1().child(Input::new(&self.rename_input).xsmall()))
                        .child(
                            Button::new(SharedString::from(format!("ren-ok-{sid}")))
                                .xsmall()
                                .primary()
                                .icon(IconName::Check)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.commit_rename_session(cx);
                                })),
                        )
                        .into_any_element()
                } else {
                    h_flex()
                        .id(SharedString::from(format!("sess-row-{sid}")))
                        .relative()
                        .overflow_hidden()
                        .w_full()
                        .px_2p5()
                        .py_2()
                        .rounded(px(6.0))
                        .items_center()
                        .justify_between()
                        .cursor_pointer()
                        .border_l_2()
                        .border_color(if is_current {
                            cx.theme().primary
                        } else if is_in_split {
                            cx.theme().primary.opacity(0.4)
                        } else {
                            cx.theme().transparent
                        })
                        .bg(if is_current {
                            cx.theme().secondary
                        } else if is_in_split {
                            cx.theme().secondary.opacity(0.45)
                        } else {
                            cx.theme().transparent
                        })
                        .hover(|s| s.bg(cx.theme().secondary))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.attach_or_focus_session(&srv_click, sid, None, window, cx);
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
                                        .child(leading_icon)
                                        .child(
                                            div()
                                                .flex_1()
                                                .truncate()
                                                .text_xs()
                                                .font_weight(if is_current {
                                                    gpui::FontWeight::SEMIBOLD
                                                } else {
                                                    gpui::FontWeight::MEDIUM
                                                })
                                                .text_color(cx.theme().foreground)
                                                .child(SharedString::from(sess.name.clone())),
                                        ),
                                )
                                .children(meta_sub.map(|sub| {
                                    div()
                                        .pl_6()
                                        .truncate()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(sub)
                                }))
                                .children(status_line),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_0p5()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(
                                    Button::new(SharedString::from(format!("sess-ren-{sid}")))
                                        .xsmall()
                                        .ghost()
                                        .icon(GatetermIcon::Pencil)
                                        .tooltip(locale.t("重命名会话", "Rename Session"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.start_rename_session(
                                                srv_ren.clone(),
                                                sid,
                                                sname.clone(),
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("sess-kill-{sid}")))
                                        .xsmall()
                                        .ghost()
                                        .icon(IconName::Close)
                                        .tooltip(locale.t("关闭并终止会话", "Close & Kill Session"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.kill_session(&srv_kill, sid, cx);
                                        })),
                                ),
                        )
                        .children(progress_bar.map(|(p, accent)| {
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                .h(px(2.0))
                                .bg(cx.theme().muted_foreground.opacity(0.14))
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui::relative(p as f32 / 100.0))
                                        .bg(accent),
                                )
                        }))
                        .into_any_element()
                };

                session_list = session_list.child(item);
            }
        }

        v_flex()
            .size_full()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                // Servers section
                v_flex()
                    .w_full()
                    .p_2p5()
                    .gap_1p5()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .px_1()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().muted_foreground)
                                    .child(locale.t("服务器", "SERVERS")),
                            )
                            .child(
                                Button::new("add-remote-server")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Plus)
                                    .tooltip(locale.t("添加远程服务器", "Add Remote Server"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_add_server_dialog(window, cx);
                                    })),
                            ),
                    )
                    .child(srv_section),
            )
            .child(
                // Sessions list (with per-server Agent Session History & New Session actions)
                v_flex()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .p_2()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .px_1()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().muted_foreground)
                                    .child(locale.t("会话列表", "SESSIONS")),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        Button::new("sidebar-sessions-history")
                                            .xsmall()
                                            .ghost()
                                            .icon(GatetermIcon::History)
                                            .tooltip(locale.t(
                                                "当前服务器 Agent 历史会话 (Ctrl+Shift+H)",
                                                "Agent Session History (Ctrl+Shift+H)",
                                            ))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.open_history_modal(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("sidebar-sessions-new")
                                            .xsmall()
                                            .secondary()
                                            .icon(IconName::Plus)
                                            .tooltip(locale.t(
                                                "新建会话 (Ctrl+Shift+N)",
                                                "New Session (Ctrl+Shift+N)",
                                            ))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.open_new_session_modal(window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("sidebar-sessions-scroll")
                            .flex_1()
                            .w_full()
                            .overflow_y_scrollbar()
                            .child(session_list),
                    ),
            )
            .into_any_element()
    }
}

impl Render for GatetermWorkbench {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.inline_image_cache.borrow_mut().begin_render_pass();

        if (self.quit_confirm_modal.open || self.hooks_onboarding_modal.open)
            && !self.focus_handle.is_focused(window)
        {
            self.pending_focus_terminal = false;
            window.focus(&self.focus_handle, cx);
        }

        if self.pending_focus_terminal
            && !self.settings_modal.open
            && !self.new_session_modal.open
            && !self.history_modal.open
            && !self.server_dialog.open
            && !self.update_modal.open
            && !self.open_path_modal.open
            && !self.file_viewer_modal.open
            && !self.hooks_onboarding_modal.open
            && !self.quit_confirm_modal.open
            && !self.terminal_search_open
        {
            if let Some(tab) = self.tabs.get(self.active_tab_idx) {
                self.pending_focus_terminal = false;
                tab.focus_active(window, cx);
            }
        }

        if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
            tab.sync_active_from_focus(window, cx);
        }

        let desired_window_title = if let Some(tab) = self.tabs.get(self.active_tab_idx) {
            let t = tab.title(cx);
            if t.trim().is_empty() || t == "Gateterm" {
                "Gateterm".to_string()
            } else {
                format!("Gateterm — {t}")
            }
        } else {
            "Gateterm".to_string()
        };
        if desired_window_title != self.last_window_title {
            self.last_window_title = desired_window_title.clone();
            window.set_window_title(&desired_window_title);
        }

        let title_bar = self.render_title_bar(cx);
        let sidebar = self.render_sidebar(cx);
        let pending_banner = render_pending_banners(self, cx);
        let terminal_search_bar = self.render_terminal_search_bar(cx);

        let center_body: AnyElement = if let Some(tab) = self.tabs.get(self.active_tab_idx) {
            match tab.view_mode {
                TabViewMode::Chat => {
                    let (srv_id, sid) = tab.active_session_key(cx);
                    render_chat_view(self, &srv_id, sid, cx)
                }
                TabViewMode::Terminal => {
                    let focused_id = Some(tab.active_terminal.entity_id());
                    if let Some(zoomed) = &tab.zoomed_terminal {
                        div().size_full().child(zoomed.clone()).into_any_element()
                    } else {
                        tab.root.render(focused_id, cx)
                    }
                }
            }
        } else {
            let locale = self.locale;
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .bg(cx.theme().background)
                .child(
                    Icon::new(GatetermIcon::Terminal)
                        .large()
                        .text_color(cx.theme().muted_foreground),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(locale.t(
                            "当前没有打开的终端会话",
                            "No open terminal session",
                        )),
                )
                .child(
                    Button::new("empty-new-session")
                        .primary()
                        .icon(IconName::Plus)
                        .label(locale.t("新建会话", "New Session"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_new_session_modal(window, cx);
                        })),
                )
                .into_any_element()
        };

        self.file_viewer_modal.ensure_html_webview(window, cx);

        let new_session_modal = render_new_session_modal(self, cx);
        let history_modal = render_history_modal(self, cx);
        let server_dialog = render_server_dialog(self, cx);
        let settings_modal = render_settings_modal(self, cx);
        let update_modal = render_update_modal(self, cx);
        let open_path_modal = render_open_path_modal(self, cx);
        let file_viewer_modal = render_file_viewer_modal(self, window, cx);
        let hooks_onboarding_modal = render_hooks_onboarding_modal(self, cx);
        let quit_confirm_modal = render_quit_confirm_modal(self, cx);

        let main_workspace = v_flex()
            .size_full()
            .relative()
            .overflow_hidden()
            .children(pending_banner)
            .child(
                div()
                    .flex_1()
                    .size_full()
                    .relative()
                    .overflow_hidden()
                    .child(center_body)
                    .children(terminal_search_bar),
            );

        let body_area: AnyElement = if self.sidebar_collapsed {
            main_workspace.into_any_element()
        } else {
            h_resizable("gateterm-main-split")
                .child(
                    resizable_panel()
                        .size(px(236.0))
                        .size_range(px(180.0)..px(420.0))
                        .child(sidebar),
                )
                .child(resizable_panel().child(main_workspace))
                .into_any_element()
        };

        let srv_action_new = self.active_server_id.clone();
        let srv_action_sh = self.active_server_id.clone();
        let srv_action_sv = self.active_server_id.clone();

        v_flex()
            .id("gateterm-workbench-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let key = ev.keystroke.key.to_ascii_lowercase();
                let m = &ev.keystroke.modifiers;
                if key == "escape" && !m.control && !m.alt && !m.platform && !m.shift {
                    if this.quit_confirm_modal.open {
                        this.close_quit_confirm_modal(cx);
                        window.prevent_default();
                        cx.stop_propagation();
                    } else if this.hooks_onboarding_modal.open {
                        this.close_hooks_onboarding_modal(cx);
                        window.prevent_default();
                        cx.stop_propagation();
                    } else if this.file_viewer_modal.open {
                        this.close_file_viewer(window, cx);
                        window.prevent_default();
                        cx.stop_propagation();
                    } else if this.open_path_modal.open {
                        this.close_open_path_modal(window, cx);
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                }
            }))
            .on_action(cx.listener(move |this, _: &NewShellSession, _, cx| {
                if this.file_viewer_modal.open || this.open_path_modal.open {
                    return;
                }
                this.create_new_session(&srv_action_new, None, None, None, None, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenNewSessionMenu, window, cx| {
                if this.file_viewer_modal.open || this.open_path_modal.open {
                    return;
                }
                this.open_new_session_modal(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                if this.file_viewer_modal.open || this.open_path_modal.open {
                    return;
                }
                this.sidebar_collapsed = !this.sidebar_collapsed;
                this.pending_focus_terminal = true;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleTerminalSearch, window, cx| {
                if this.file_viewer_modal.open || this.open_path_modal.open {
                    return;
                }
                this.toggle_terminal_search(window, cx);
            }))
            .on_action(cx.listener(move |this, _: &SplitHorizontal, _, cx| {
                if this.file_viewer_modal.open || this.open_path_modal.open {
                    return;
                }
                this.create_new_session(
                    &srv_action_sh,
                    None,
                    None,
                    None,
                    Some(SplitAxis::Horizontal),
                    cx,
                );
            }))
            .on_action(cx.listener(move |this, _: &SplitVertical, _, cx| {
                if this.file_viewer_modal.open || this.open_path_modal.open {
                    return;
                }
                this.create_new_session(
                    &srv_action_sv,
                    None,
                    None,
                    None,
                    Some(SplitAxis::Vertical),
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &ToggleZoomPane, _, cx| {
                if this.file_viewer_modal.open || this.open_path_modal.open {
                    return;
                }
                if let Some(tab) = this.tabs.get_mut(this.active_tab_idx) {
                    tab.toggle_zoom();
                    this.pending_focus_terminal = true;
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &FocusNextPane, window, cx| {
                if this.file_viewer_modal.open || this.open_path_modal.open {
                    return;
                }
                if let Some(tab) = this.tabs.get_mut(this.active_tab_idx) {
                    tab.focus_next_pane(window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleChatView, window, cx| {
                if this.file_viewer_modal.open || this.open_path_modal.open {
                    return;
                }
                let next = this
                    .tabs
                    .get(this.active_tab_idx)
                    .map(|t| {
                        if t.view_mode == TabViewMode::Chat {
                            TabViewMode::Terminal
                        } else {
                            TabViewMode::Chat
                        }
                    })
                    .unwrap_or(TabViewMode::Terminal);
                this.set_active_tab_view_mode(next, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenHistoryModal, _, cx| {
                if this.file_viewer_modal.open || this.open_path_modal.open {
                    return;
                }
                this.open_history_modal(cx);
            }))
            .on_action(cx.listener(|this, _: &OpenPathModal, window, cx| {
                if this.file_viewer_modal.open
                    || this.settings_modal.open
                    || this.new_session_modal.open
                    || this.history_modal.open
                    || this.server_dialog.open
                    || this.update_modal.open
                    || this.hooks_onboarding_modal.open
                    || this.quit_confirm_modal.open
                {
                    return;
                }
                if this.open_path_modal.open {
                    let fh = this.open_path_input.read(cx).focus_handle(cx);
                    window.focus(&fh, cx);
                    return;
                }
                this.open_manual_path_modal(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSettingsModal, window, cx| {
                if this.file_viewer_modal.open || this.open_path_modal.open {
                    return;
                }
                this.open_settings_modal(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseActivePane, _, cx| {
                if this.file_viewer_modal.open || this.open_path_modal.open {
                    return;
                }
                let idx = this.active_tab_idx;
                this.close_pane_or_tab(idx, None, cx);
            }))
            .child(title_bar)
            .child(div().flex_1().size_full().overflow_hidden().child(body_area))
            .children(new_session_modal)
            .children(history_modal)
            .children(server_dialog)
            .children(settings_modal)
            .children(update_modal)
            .children(open_path_modal)
            .children(file_viewer_modal)
            .children(hooks_onboarding_modal)
            .children(quit_confirm_modal)
    }
}

pub fn resolve_manual_open_base_cwd(
    view_mode: Option<TabViewMode>,
    session_cwd: Option<&str>,
    agent_cwd: Option<&str>,
) -> Option<String> {
    let sess = session_cwd.map(str::trim).filter(|s| !s.is_empty());
    let agent = agent_cwd.map(str::trim).filter(|s| !s.is_empty());
    match view_mode {
        Some(TabViewMode::Chat) => agent.or(sess).map(str::to_string),
        Some(TabViewMode::Terminal) => sess.or(agent).map(str::to_string),
        None => None,
    }
}

pub fn format_short_cwd(cwd: &str) -> String {
    let trimmed = cwd.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return String::new();
    }
    let parts: Vec<&str> = trimmed
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .collect();
    match parts.as_slice() {
        [] => trimmed.to_string(),
        [only] => (*only).to_string(),
        [.., parent, leaf] => format!("{parent}/{leaf}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_cwd_extracts_tail_components() {
        assert_eq!(format_short_cwd(r"D:\online\Octoterm"), "online/Octoterm");
        assert_eq!(format_short_cwd("/home/dev/projects/gateterm/"), "projects/gateterm");
        assert_eq!(format_short_cwd("Octoterm"), "Octoterm");
    }

    #[test]
    fn manual_open_base_cwd_prefers_agent_in_chat_and_session_in_terminal() {
        assert_eq!(
            resolve_manual_open_base_cwd(
                Some(TabViewMode::Chat),
                Some("/srv/session"),
                Some("/srv/agent"),
            ),
            Some("/srv/agent".to_string())
        );
        assert_eq!(
            resolve_manual_open_base_cwd(Some(TabViewMode::Chat), Some("/srv/session"), Some("  ")),
            Some("/srv/session".to_string())
        );
        assert_eq!(
            resolve_manual_open_base_cwd(
                Some(TabViewMode::Terminal),
                Some("/srv/session"),
                Some("/srv/agent"),
            ),
            Some("/srv/session".to_string())
        );
        assert_eq!(
            resolve_manual_open_base_cwd(Some(TabViewMode::Terminal), None, Some("/srv/agent")),
            Some("/srv/agent".to_string())
        );
        assert_eq!(
            resolve_manual_open_base_cwd(None, Some("/srv/session"), Some("/srv/agent")),
            None
        );
    }
}
