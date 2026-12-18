//! First-run AI Agent Hooks onboarding modal and 3-way Quit Confirmation modal for `desktop-native`.

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    Styled as _, div, px,
};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    h_flex, v_flex,
};

use super::app::GatetermWorkbench;
use crate::i18n::Locale;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingDecision {
    SkipAlreadyPrompted,
    SkipDisabled,
    MarkSilentInstalled,
    PromptUser,
}

pub fn decide_hooks_onboarding(
    already_prompted: bool,
    install_enabled: bool,
    statuses: &[gateterm_server::agent::AgentStatus],
) -> OnboardingDecision {
    if already_prompted {
        return OnboardingDecision::SkipAlreadyPrompted;
    }
    if !install_enabled {
        return OnboardingDecision::SkipDisabled;
    }
    let any_installed = statuses.iter().any(|s| {
        matches!(
            s.integration,
            gateterm_server::agent::Integration::Installed
                | gateterm_server::agent::Integration::NeedsActivation
        )
    });
    if any_installed {
        OnboardingDecision::MarkSilentInstalled
    } else {
        OnboardingDecision::PromptUser
    }
}

#[derive(Debug, Clone, Default)]
pub struct HooksOnboardingModalState {
    pub open: bool,
}

#[derive(Debug, Clone, Default)]
pub struct QuitConfirmModalState {
    pub open: bool,
    pub active_sessions: usize,
}

/// Returns `(warning_headline, save_detail, remote_subnote)` for the 3-way quit confirmation modal.
pub fn quit_confirm_copy(active_sessions: usize, locale: Locale) -> (String, String, String) {
    let headline = match (active_sessions, locale) {
        (1, Locale::ZhCn) => "当前有 1 个本地终端或 Agent 会话正在运行。".to_string(),
        (1, Locale::En) => "1 local terminal or AI Agent session is currently running.".to_string(),
        (n, Locale::ZhCn) => format!("当前有 {n} 个本地终端或 Agent 会话正在运行。"),
        (n, Locale::En) => {
            format!("{n} local terminal or AI Agent sessions are currently running.")
        }
    };
    let detail = locale
        .t(
            "选择「保存会话并退出」将记录当前所有普通终端（启动命令、工作目录与标签名）及已安装 Hook 的 Agent 会话，下次打开 Gateterm 时自动恢复；选择「直接退出」将立即终止这些本地会话且不保留快照。",
            "Choose \"Save & Quit\" to snapshot your active local terminals (command, directory, and tab name) and hooked AI Agent sessions so they resume automatically next time you launch Gateterm. Choose \"Quit Without Saving\" to terminate them immediately.",
        )
        .to_string();
    let remote = locale
        .t(
            "注：远程服务器上的会话不受退出本地客户端影响。",
            "Note: Sessions running on remote servers are unaffected by quitting this local client.",
        )
        .to_string();
    (headline, detail, remote)
}

#[inline(never)]
pub fn render_hooks_onboarding_modal(
    workbench: &GatetermWorkbench,
    cx: &mut Context<GatetermWorkbench>,
) -> Option<AnyElement> {
    if !workbench.hooks_onboarding_modal.open {
        return None;
    }

    let locale = workbench.locale;

    let dialog = v_flex()
        .id("hooks-onboarding-card")
        .occlude()
        .w(px(500.0))
        .rounded(px(8.0))
        .bg(cx.theme().background)
        .border_1()
        .border_color(cx.theme().border)
        .overflow_hidden()
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            h_flex()
                .w_full()
                .px_4()
                .py_3()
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
                            Icon::new(IconName::Bot)
                                .small()
                                .text_color(cx.theme().primary),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(cx.theme().foreground)
                                .child(locale.t("配置 AI Agent 钩子集成", "Set Up AI Agent Hooks")),
                        ),
                )
                .child(
                    Button::new("hooks-onboarding-close")
                        .xsmall()
                        .ghost()
                        .icon(IconName::Close)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_hooks_onboarding_modal(cx);
                        })),
                ),
        )
        .child(
            v_flex()
                .w_full()
                .p_4()
                .gap_3()
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().foreground)
                        .child(locale.t(
                            "欢迎使用 Gateterm！建议为本机的 AI 编程助手（如 Claude Code、Codex、Gemini CLI 等）一键安装 Gateterm Agent Hooks：",
                            "Welcome to Gateterm! Install Gateterm Agent Hooks for your local AI coding agents (Claude Code, Codex, Gemini CLI, etc.) in one click:",
                        )),
                )
                .child(
                    v_flex()
                        .w_full()
                        .p_3()
                        .gap_1p5()
                        .rounded(px(6.0))
                        .bg(cx.theme().secondary.opacity(0.45))
                        .border_1()
                        .border_color(cx.theme().border)
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(locale.t(
                            "• 在侧边栏、Web 端与手机端实时查看 Agent 运行状态并远程批准待确认请求",
                            "• Monitor live agent states and approve pending tool requests from desktop, Web, or mobile",
                        ))
                        .child(locale.t(
                            "• 随时切换结构化对话视图浏览与搜索历史会话记录",
                            "• Browse structured chat transcripts and search past agent session history",
                        ))
                        .child(locale.t(
                            "• 退出 Gateterm 时支持保存正在运行的 Agent 会话，下次打开自动恢复上下文",
                            "• Save running Agent sessions on quit and automatically resume them on next launch",
                        )),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .px_4()
                .py_3()
                .items_center()
                .justify_end()
                .gap_2()
                .bg(cx.theme().tab_bar)
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    Button::new("hooks-onboarding-later")
                        .small()
                        .ghost()
                        .label(locale.t("稍后再说", "Later"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_hooks_onboarding_modal(cx);
                        })),
                )
                .child(
                    Button::new("hooks-onboarding-go")
                        .small()
                        .primary()
                        .icon(IconName::Settings)
                        .label(locale.t("前往设置安装", "Open Agent Settings"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.accept_hooks_onboarding_to_settings(window, cx);
                        })),
                ),
        );

    Some(
        div()
            .id("hooks-onboarding-backdrop")
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(gpui::black().opacity(0.55))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_hooks_onboarding_modal(cx);
                }),
            )
            .child(dialog)
            .into_any_element(),
    )
}

#[inline(never)]
pub fn render_quit_confirm_modal(
    workbench: &GatetermWorkbench,
    cx: &mut Context<GatetermWorkbench>,
) -> Option<AnyElement> {
    if !workbench.quit_confirm_modal.open {
        return None;
    }

    let locale = workbench.locale;
    let count = workbench.quit_confirm_modal.active_sessions.max(1);
    let (headline, detail, remote) = quit_confirm_copy(count, locale);
    let warning_color = cx.theme().warning;

    let dialog = v_flex()
        .id("quit-confirm-card")
        .occlude()
        .w(px(540.0))
        .rounded(px(8.0))
        .bg(cx.theme().background)
        .border_1()
        .border_color(cx.theme().border)
        .overflow_hidden()
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            h_flex()
                .w_full()
                .px_4()
                .py_3()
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
                            Icon::new(IconName::TriangleAlert)
                                .small()
                                .text_color(warning_color),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(cx.theme().foreground)
                                .child(locale.t("确认退出 Gateterm", "Quit Gateterm?")),
                        ),
                )
                .child(
                    Button::new("quit-confirm-close")
                        .xsmall()
                        .ghost()
                        .icon(IconName::Close)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_quit_confirm_modal(cx);
                        })),
                ),
        )
        .child(
            v_flex()
                .w_full()
                .p_4()
                .gap_3()
                .child(
                    h_flex()
                        .w_full()
                        .p_2p5()
                        .gap_2()
                        .items_start()
                        .rounded(px(6.0))
                        .bg(warning_color.opacity(0.12))
                        .border_1()
                        .border_color(warning_color.opacity(0.45))
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .small()
                                .text_color(warning_color),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(warning_color)
                                .child(SharedString::from(headline)),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().foreground)
                        .child(SharedString::from(detail)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(remote)),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .px_4()
                .py_3()
                .items_center()
                .justify_between()
                .gap_2()
                .bg(cx.theme().tab_bar)
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    Button::new("quit-confirm-cancel")
                        .small()
                        .ghost()
                        .label(locale.t("取消", "Cancel"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_quit_confirm_modal(cx);
                        })),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Button::new("quit-confirm-discard")
                                .small()
                                .with_variant(ButtonVariant::Danger)
                                .label(locale.t("直接退出", "Quit Without Saving"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_quit_with_choice(false, cx);
                                })),
                        )
                        .child(
                            Button::new("quit-confirm-save")
                                .small()
                                .primary()
                                .label(locale.t("保存会话并退出", "Save & Quit"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_quit_with_choice(true, cx);
                                })),
                        ),
                ),
        );

    Some(
        div()
            .id("quit-confirm-backdrop")
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(gpui::black().opacity(0.55))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_quit_confirm_modal(cx);
                }),
            )
            .child(dialog)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gateterm_server::agent::{AgentStatus, Confidence, Detected, Integration};

    fn sample_status(integration: Integration) -> AgentStatus {
        AgentStatus {
            id: "sample-agent",
            name: "Sample Agent",
            detected: Detected {
                installed: true,
                confidence: Confidence::High,
                reason: "cli",
                detail: "found".into(),
                config_path: None,
            },
            integration,
            activation: None,
            conflicts: Vec::new(),
        }
    }

    #[test]
    fn decide_hooks_onboarding_covers_all_four_outcomes() {
        let not_installed = vec![sample_status(Integration::NotInstalled)];
        let already_installed = vec![
            sample_status(Integration::NotInstalled),
            sample_status(Integration::Installed),
        ];
        let needs_activation = vec![sample_status(Integration::NeedsActivation)];

        assert_eq!(
            decide_hooks_onboarding(true, true, &not_installed),
            OnboardingDecision::SkipAlreadyPrompted
        );
        assert_eq!(
            decide_hooks_onboarding(false, false, &not_installed),
            OnboardingDecision::SkipDisabled
        );
        assert_eq!(
            decide_hooks_onboarding(false, true, &already_installed),
            OnboardingDecision::MarkSilentInstalled
        );
        assert_eq!(
            decide_hooks_onboarding(false, true, &needs_activation),
            OnboardingDecision::MarkSilentInstalled
        );
        assert_eq!(
            decide_hooks_onboarding(false, true, &not_installed),
            OnboardingDecision::PromptUser
        );
        assert_eq!(
            decide_hooks_onboarding(false, true, &[]),
            OnboardingDecision::PromptUser
        );
    }

    #[test]
    fn quit_confirm_copy_formats_singular_and_plural_in_both_locales() {
        let (zh_one, zh_detail, _) = quit_confirm_copy(1, Locale::ZhCn);
        assert!(zh_one.contains("1 个"));
        assert!(zh_detail.contains("保存会话并退出"));

        let (en_one, _, _) = quit_confirm_copy(1, Locale::En);
        assert!(en_one.contains("1 local terminal"));

        let (en_three, en_detail, _) = quit_confirm_copy(3, Locale::En);
        assert!(en_three.contains("3 local terminal"));
        assert!(en_detail.contains("Save & Quit"));
    }
}
