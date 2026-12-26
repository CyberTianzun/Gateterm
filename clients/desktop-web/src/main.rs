// GUI 进程不要控制台窗口
#![cfg_attr(windows, windows_subsystem = "windows")]

use anyhow::{Context, Result};
use gateterm_desktop_web::app::{App, Startup, UserEvent};
use gateterm_desktop_web::supervisor::Supervisor;
use gateterm_desktop_web::{configfile, dialog, logs, single_instance};
use gateterm_desktop_web::i18n::Locale;
use gateterm_server::config::Config;
use winit::event_loop::EventLoop;

/// 致命失败:先弹框把原因摆到用户面前,再把错误原样交回去。
///
/// 这几条路径以前只是让 `main` 返回 `Err` —— 也就是只打到 stderr,而这个进程恰恰
/// 没有可见的 stderr(见 [`logs`] 的模块注释)。用户双击 .app,什么都不会发生,
/// 连日志都没有:第一个可能失败的就是日志自己。Task 9 立的规矩是「启动失败不再让
/// GUI 消失」,配置坏了和端口占用有兜底,基础设施失败也得有。
///
/// 用 `{e:#}` 而不是 `{e}`:anyhow 的 Display 只有最外层那一句,用户真正需要的原因
/// (路径是哪个、是权限不足还是目录不存在)全在 cause 链里。
fn or_report<T>(title: &str, what: &str, r: Result<T>) -> Result<T> {
    if let Err(e) = &r {
        // 日志还没起来时这行是空转,起来了就多留一份底 —— 两种情况都不用特判。
        tracing::error!(error = %format!("{e:#}"), "{what}");
        dialog::fatal(title, &format!("{what}\n\n{e:#}"));
    }
    r
}

fn main() -> Result<()> {
    // 设置页安装的 command hook 指向 current_exe(),也就是 desktop 自身。
    // 必须在日志、单实例锁和 GUI 初始化之前转发,否则每个 hook 都会启动桌面程序。
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("hook") {
        let code = args.next().map_or(0, |url| gateterm_server::agent::hook_cli::run(&url));
        std::process::exit(code);
    }
    if let Some(code) = gateterm_server::mcp::cli::try_run_from_env() {
        std::process::exit(code);
    }
    if let Some(code) = gateterm_updater::apply::try_run_from_env() {
        std::process::exit(code);
    }

    let language = configfile::language();
    let web_host = configfile::web_host();
    let locale = language.resolve(Locale::system());
    let failed_to_start = locale.text("gateterm 无法启动", "gateterm could not start");
    let log_path = or_report(failed_to_start, locale.text("日志初始化失败。", "Could not initialize logging."), logs::init())?;

    let config_path =
        or_report(failed_to_start, locale.text("无法确定配置目录。", "Cannot locate the configuration directory."), configfile::default_path())?;
    let lock_path = config_path.with_file_name("gateterm.lock");
    let lock = single_instance::acquire(&lock_path);
    let guard = match or_report(failed_to_start, locale.text("无法获取单实例锁。", "Could not acquire the application lock."), lock)? {
        Some(g) => g,
        None => {
            // 这不是错误,是正常分支 —— 但必须吭一声。托盘常驻应用被重复启动是家常
            // 便饭(开机自启已经起过一份,用户又去点了一次图标),静默退出的观感就是
            // 「点了没反应」,用户只会接着再点几次。何况托盘图标在 Windows 上默认收
            // 在溢出区里,「它已经在跑了」这件事用户未必看得见。
            tracing::warn!("已有 gateterm-desktop-web 实例在运行,退出");
            dialog::notice(
                locale.text("gateterm 已在运行", "gateterm is already running"),
                locale.text("gateterm 已经在后台运行了。\n\n\
                 可以在系统托盘(macOS 是右上角菜单栏)里找到它的图标,\
                 从那里打开 Web 客户端或设置。",
                    "gateterm is already running in the background.\n\nFind its icon in the system tray (the menu bar on macOS) to open the web client or settings."),
            );
            return Ok(());
        }
    };

    // 配置坏了绝不能让 GUI 消失 —— 用户正是要靠这个 GUI 去修它。原因要留住,
    // 一路带进设置窗口的横幅里,否则用户只看到「设置全变回默认值了」。
    let (config, config_error) = match Config::load(None) {
        Ok(c) => (c, None),
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "配置文件解析失败,先用默认值起来");
            (Config::default(), Some(format!("{e:#}")))
        }
    };
    // 冗余的第二道防线,不是唯一防线:`resolve_token` 现在自己就会把空白值归一成
    // 「没配」并 trim 掉前后空白,单靠它已经足够。留着这一层是因为空 token 生效的
    // 后果是全网卡无鉴权的终端(server 侧鉴权是 `token == state.token` 的字面比较,
    // 空对空一律放行),而这条路径很现实:设置界面写着「留空表示不固定」,旁边还有
    // 「打开 config.toml」按钮把用户直接引到文件里。同 `Supervisor::restart` 开头的
    // `ensure!`,纵深防御。
    let (token, _) = gateterm_server::config::resolve_token(
        None,
        config.token.clone().filter(|t| !t.trim().is_empty()),
    );

    let rt = or_report(
        failed_to_start,
        locale.text("无法创建 tokio runtime。", "Could not start the background runtime."),
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("无法创建 tokio runtime"),
    )?;

    // 必须在任何会话 spawn 之前:密钥要跨重启不变,见 `store::hook_token`
    gateterm_server::agent::store::init_hook_token(
        gateterm_server::agent::store::default_hook_token_path().as_deref(),
    );
    let mut sup = Supervisor::with_clipboard(
        1 << 20,
        config.window_size,
        &config.launchers,
        config.agents,
        config.web_title.clone(),
        config.mcp.clone(),
        config.clipboard,
    )
    .with_files(config.files.clone());
    // 系统剪贴板监听跟 SessionManager 同寿命(见 gateterm_server::clipboard)
    if config.clipboard.host_watch {
        gateterm_server::clipboard::start_host_watch(sup.manager().clone());
    }
    // Cloud 推送通知器跟 SessionManager 同寿命,不随 HTTP 层重建;没登录时它什么也不发。
    {
        let _rt = rt.enter();
        gateterm_server::cloud::notifier::spawn(
            sup.manager().clone(),
            sup.agent_sessions().clone(),
            sup.cloud_creds().clone(),
        );
    }
    // 监听失败同样不是退出的理由:端口被占用时用户要能打开设置窗口换一个端口。
    // 配置文件没写 listen 时用 desktop 自己的默认:全网卡。理由与前提见
    // `gateterm_server::config::desktop_default_listen` 的文档注释。
    let listen = config.listen.unwrap_or_else(gateterm_server::config::desktop_default_listen);
    let listen_error = match rt.block_on(sup.restart(listen, token)) {
        Ok(addr) => {
            tracing::info!(%addr, "已监听");
            if let Some(snap_path) =
                gateterm_server::session::persist::default_snapshot_path("desktop-web")
            {
                let restored = rt.block_on(sup.restore_saved_sessions(&snap_path));
                if !restored.is_empty() {
                    tracing::info!(count = restored.len(), "已恢复上次保存的会话");
                }
            }
            None
        }
        Err(e) => {
            // 用 `{e:#}` 而不是 `%e`:`%e` 只有最外层的 “无法监听 127.0.0.1:7683”,
            // 而用户真正需要的是里层原因(端口被占用 还是 权限不足)。托盘「查看日志」
            // 和设置窗口的横幅都靠这一份文字。
            tracing::error!(error = %format!("{e:#}"), "启动时监听失败");
            Some(format!("{e:#}"))
        }
    };

    let mut builder = EventLoop::<UserEvent>::with_user_event();
    // 托盘常驻应用不占 Dock、不接管菜单栏。必须在 build() 之前设,构建完再改没有效果。
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory);
        // 默认会在启动瞬间把前台应用踢下去抢焦点(activate_ignoring_other_apps 默认
        // true)。一个开机自启的托盘常驻应用这么干不合常规——用户当时在忙别的事,
        // 不该被 gateterm 打断,关掉这个行为。
        builder.with_activate_ignoring_other_apps(false);
    }
    let event_loop =
        or_report(failed_to_start, locale.text("无法创建事件循环。", "Could not create the event loop."), builder.build().context("Could not create the event loop"))?;
    let proxy = event_loop.create_proxy();
    // 清理上次更新残留(.bak 与临时解压目录)并检查是否发生过回滚:放在独立线程里以免阻塞启动。
    {
        let cleanup_proxy = proxy.clone();
        std::thread::spawn(move || {
            let Ok(current_exe) = std::env::current_exe() else {
                return;
            };
            let Ok(cache_root) = gateterm_updater::updates_cache_dir() else {
                return;
            };
            if let Some(err_msg) = gateterm_updater::cleanup_after_start(&current_exe, &cache_root) {
                tracing::warn!(error = %err_msg, "上次自更新失败并已回滚");
                let _ = cleanup_proxy.send_event(UserEvent::RollbackNotice(err_msg));
            }
        });
    }
    // config 在 Supervisor::new 里只是被借用,这里把整份连同两条启动失败原因
    // 一起交给 App:配置做只读展示,错误做横幅 + 状态行。
    let startup = Startup { language, web_host, config, config_error, listen_error };
    let mut app = App::new(rt, sup, proxy, log_path, startup, guard);
    // 事件循环异常退出时托盘也跟着没了,同样得说一声 —— 否则用户看到的是图标凭空消失。
    let ran = event_loop.run_app(&mut app).map_err(Into::into);
    or_report(locale.text("gateterm 已退出", "gateterm has exited"), locale.text("事件循环异常退出。", "The event loop stopped unexpectedly."), ran)?;
    Ok(())
}
