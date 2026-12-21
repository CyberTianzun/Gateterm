use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use alacritty_terminal::vte::ansi::Rgb;
use anyhow::{Context, Result, bail};
use bytes::Bytes;
use gateterm_protocol::{SessionInfo, TermColors};
use portable_pty::{Child, ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::sync::broadcast;

use crate::config::{ClipboardConfig, WindowSize};

use super::buffer::SeqBuffer;
use super::grid::{CursorPos, InputModes, SessionGrid, TitleState};
use super::osc52::{Osc52Filter, Osc7501Report};

/// 同一段文本在这个时间内再次投递给同一个 attach 时视为重复(Claude Code 在
/// Windows 上会同时发 OSC 52 和调 PowerShell 写系统剪贴板,PowerShell 冷启动可慢至数秒,
/// 两条路都会到这里)。
const CLIPBOARD_DEDUP: Duration = Duration::from_secs(5);

/// 一次 `clipboard` 控制消息里文本的上限(UTF-8 字节)。超过的直接丢弃,不截断 ——
/// 截一半的复制结果比没复制更容易坑人。
pub const MAX_CLIPBOARD_TEXT: usize = 1024 * 1024;

/// 进程内单调毫秒数(从第一次调用起算,0 留给「从未」)。
fn monotonic_ms() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    let base = *BASE.get_or_init(Instant::now);
    base.elapsed().as_millis() as u64 + 1
}

/// `#rrggbb`。
fn parse_hex_color(s: &str) -> Result<Rgb> {
    let hex = s.strip_prefix('#').context("missing #")?;
    if hex.len() != 6 || !hex.is_ascii() {
        bail!("expected #rrggbb, got {s:?}");
    }
    let channel = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).context("not hex");
    Ok(Rgb {
        r: channel(0)?,
        g: channel(2)?,
        b: channel(4)?,
    })
}

pub const BROADCAST_CAP: usize = 256;
const PTY_READ_BUF_LEN: usize = 8192;
const COALESCE_PARSE_MAX: usize = 64 * 1024;

/// 贪婪合并排队中的 PTY 字节切片，在单次 `shared.lock()` 中批量推进 VT 解析与环形缓冲。
fn coalesce_pty_chunks(
    first: Vec<u8>,
    rx: &std::sync::mpsc::Receiver<Vec<u8>>,
    cap: usize,
) -> Vec<u8> {
    let mut batch = first;
    let mut last_len = batch.len().max(1);
    while batch.len().saturating_add(last_len) <= cap {
        match rx.try_recv() {
            Ok(next) => {
                last_len = next.len().max(1);
                batch.extend_from_slice(&next);
            }
            Err(_) => break,
        }
    }
    batch
}

/// 尺寸下界:某个客户端上报 1×1(手机上软键盘顶掉整个视口时真会发生)不该把
/// 会话压死,更不该让别人跟着一起被压死。
const MIN_COLS: u16 = 20;
const MIN_ROWS: u16 = 5;

#[derive(Debug, Clone)]
pub enum SessionOutput {
    Data {
        end_seq: u64,
        bytes: Bytes,
    },
    /// 权威尺寸变了(见 `Session::apply_size`)。每个 attach 的泵都会把它转成
    /// `ServerMsg::Resized` 发给自己那一端。
    Resized {
        cols: u16,
        rows: u16,
        revision: u64,
    },
    /// Terminal title updated or reset via OSC 0/2.
    Title {
        seq: u64,
        title: Option<String>,
    },
    Exited,
    /// 待复制的文本,**只有** attach 席位号为 `target` 的那个泵会转发它(见
    /// `Session::deliver_clipboard`)。借用同一条广播只是为了少一套通道,语义上是点对点。
    Clipboard {
        target: u64,
        text: Arc<str>,
    },
}

/// Low-traffic program status events decoupled from `SessionOutput::Data`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionProgramEvent {
    Report {
        session_id: u64,
        report: Osc7501Report,
    },
    SessionClosed {
        session_id: u64,
    },
}

pub struct Snapshot {
    pub end_seq: u64,
    pub repaint: Vec<u8>,
    /// 这份重绘是按哪个尺寸渲染的——和 repaint 取自同一次加锁,不会错配。
    pub cols: u16,
    pub rows: u16,
    /// Internal watermark for resize events represented by this snapshot.
    pub resize_revision: u64,
}

/// Non-intrusive summary of attached human viewports and recency of human input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
pub struct HumanPresence {
    pub attached_clients: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_input_secs: Option<u64>,
}

/// Plain-text screen snapshot paired with the exact buffer `seq` under one lock.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ScreenSnapshot {
    pub session_id: u64,
    pub cols: u16,
    pub rows: u16,
    pub cursor: CursorPos,
    pub alt_screen: bool,
    pub seq: u64,
    pub exited: bool,
    pub history_available: usize,
    pub history_returned: usize,
    pub human: HumanPresence,
    pub text: String,
}

/// Replay bytes and geometry captured under the same model lock.
pub(crate) struct Replay {
    pub end_seq: u64,
    pub bytes: Vec<u8>,
    pub cols: u16,
    pub rows: u16,
    pub resize_revision: u64,
}

/// 一个 attach 的尺寸诉求。`ord` 单调递增,Latest 策略据此挑出最近的那个。
struct Desired {
    cols: u16,
    rows: u16,
    ord: u64,
}

struct Shared {
    name: String,
    manual_name: bool,
    launch_command: Option<Vec<String>>,
    cwd: Option<String>,
    grid: SessionGrid,
    buffer: SeqBuffer,
    viewports: HashMap<u64, Desired>,
    next_ord: u64,
    resize_revision: u64,
    last_resize_seq: u64,
    /// OSC 52 不进环形缓冲、不广播(见 `super::osc52`)
    osc52: Osc52Filter,
}

pub struct Session {
    pub id: u64,
    /// PTY 的根进程,用来把终端内的 CLI 与共享后台进程区分开。
    pub process_id: Option<u32>,
    created_at: u64,
    window_size: WindowSize,
    shared: Mutex<Shared>,
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    tx: broadcast::Sender<SessionOutput>,
    program_status_tx: Option<broadcast::Sender<SessionProgramEvent>>,
    exited: AtomicBool,
    next_viewport: AtomicU64,
    /// 最近一次向本会话写入输入的 attach 席位号(0 = 没有)。剪贴板只投给它。
    input_owner: AtomicU64,
    /// 那次输入的时刻(`monotonic_ms`,0 = 从未)。
    last_input_ms: AtomicU64,
    /// 上一次投递的 (席位, 文本, 时刻),用于去重。
    last_clipboard: Mutex<Option<(u64, Arc<str>, Instant)>>,
}

/// 按策略把所有 attach 的尺寸诉求归并成 pty 的权威尺寸。
///
/// 没有任何 attach 时返回 `None`,调用方保持当前尺寸不变:最后一个客户端离开
/// 时把会话弹回默认 80×24,只会让里面的应用白白重排一次。
fn effective_size(policy: WindowSize, viewports: &HashMap<u64, Desired>) -> Option<(u16, u16)> {
    let (cols, rows) = match policy {
        WindowSize::Smallest => (
            viewports.values().map(|v| v.cols).min()?,
            viewports.values().map(|v| v.rows).min()?,
        ),
        WindowSize::Largest => (
            viewports.values().map(|v| v.cols).max()?,
            viewports.values().map(|v| v.rows).max()?,
        ),
        WindowSize::Latest => {
            let latest = viewports.values().max_by_key(|v| v.ord)?;
            (latest.cols, latest.rows)
        }
    };
    Some((cols.max(MIN_COLS), rows.max(MIN_ROWS)))
}

/// 一个 attach 在会话尺寸表里的席位。析构即摘除并重算 —— detach、连接断开、
/// 泵被 abort 全走这一条路,不会把已经走掉的客户端留在表里锁着别人的尺寸。
pub struct Viewport {
    session: Arc<Session>,
    id: u64,
}

impl Viewport {
    /// 更新本 attach 的尺寸诉求。是否真的落到 pty 上由策略决定(G2)。
    pub fn set(&self, cols: u16, rows: u16) -> Result<()> {
        self.session.set_viewport(self.id, cols, rows)
    }

    /// 本 attach 在会话里的席位号,同时也是剪贴板投递的目标标识。
    pub fn id(&self) -> u64 {
        self.id
    }
}

impl Drop for Viewport {
    fn drop(&mut self) {
        // 走掉的 attach 不再是剪贴板目标;没有新输入之前,复制事件宁可丢掉也不乱投。
        let _ = self.session.input_owner.compare_exchange(
            self.id,
            0,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
        self.session
            .shared
            .lock()
            .unwrap()
            .viewports
            .remove(&self.id);
        if let Err(e) = self.session.apply_size() {
            tracing::debug!(session = self.session.id, error = %e, "resize after detach failed");
        }
    }
}

/// 选一个真实存在的启动目录。Windows 上 `$HOME` 经常没设,或是 Git Bash
/// 的 `/c/Users/...`,CreateProcess/ConPTY 都不能用。
fn default_cwd() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    #[cfg(windows)]
    {
        if let Ok(p) = std::env::var("USERPROFILE") {
            candidates.push(PathBuf::from(p));
        }
        if let (Ok(drive), Ok(path)) = (std::env::var("HOMEDRIVE"), std::env::var("HOMEPATH")) {
            candidates.push(PathBuf::from(format!("{drive}{path}")));
        }
    }
    if let Ok(p) = std::env::var("HOME") {
        candidates.push(PathBuf::from(p));
    }
    if let Some(dirs) = directories::UserDirs::new() {
        candidates.push(dirs.home_dir().to_path_buf());
    }
    for c in candidates {
        if c.is_dir() {
            return Some(c);
        }
    }
    std::env::current_dir().ok().filter(|p| p.is_dir())
}

/// 「跑什么、在哪跑」。这两个总是一起来的 —— 它们出自同一条 launcher(见
/// `crate::launcher`),分开传只会让调用点多两个可以搞混的 `None`。
#[derive(Debug, Clone, Default)]
pub struct Launch {
    /// `None` = 用内置默认 shell
    pub command: Option<Vec<String>>,
    /// `None` 或指向不存在的目录 = 用服务端默认启动目录
    pub cwd: Option<String>,
}

/// 供退出保存与启动恢复读取的会话启动快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLaunchSnapshot {
    pub id: u64,
    pub name: String,
    pub manual_name: bool,
    pub launch_command: Option<Vec<String>>,
    pub cwd: Option<String>,
}

/// Returns clipboard-trigger env overrides to inject into a spawned PTY without overwriting
/// variables already inherited from the host environment.
pub(crate) fn clipboard_env_overrides(
    cfg: ClipboardConfig,
    has_ssh: bool,
    has_pi_osc52: bool,
) -> Vec<(&'static str, &'static str)> {
    let mut vars = Vec::new();
    if !has_pi_osc52 {
        vars.push(("PI_CLIPBOARD_OSC52", "1"));
    }
    if cfg.osc52_env && !has_ssh {
        vars.push(("SSH_CONNECTION", "127.0.0.1 0 127.0.0.1 0"));
    }
    vars
}

/// Optional server-side spawn configuration passed to `Session::spawn_with_options`.
#[derive(Debug, Clone, Default)]
pub(crate) struct SpawnOptions<'a> {
    pub clipboard: ClipboardConfig,
    pub server_id: Option<&'a str>,
    pub program_status_tx: Option<broadcast::Sender<SessionProgramEvent>>,
    pub hook_port: u16,
}

impl Session {
    pub fn spawn(
        id: u64,
        name: String,
        cols: u16,
        rows: u16,
        launch: Launch,
        buffer_cap: usize,
        window_size: WindowSize,
    ) -> Result<Arc<Session>> {
        Self::spawn_with_clipboard(
            id,
            name,
            cols,
            rows,
            launch,
            buffer_cap,
            window_size,
            ClipboardConfig::default(),
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn spawn_with_clipboard(
        id: u64,
        name: String,
        cols: u16,
        rows: u16,
        launch: Launch,
        buffer_cap: usize,
        window_size: WindowSize,
        clipboard: ClipboardConfig,
        server_id: Option<&str>,
    ) -> Result<Arc<Session>> {
        Self::spawn_with_options(
            id,
            name,
            cols,
            rows,
            launch,
            buffer_cap,
            window_size,
            SpawnOptions {
                clipboard,
                server_id,
                program_status_tx: None,
                hook_port: 0,
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_with_options(
        id: u64,
        name: String,
        cols: u16,
        rows: u16,
        launch: Launch,
        buffer_cap: usize,
        window_size: WindowSize,
        options: SpawnOptions<'_>,
    ) -> Result<Arc<Session>> {
        let SpawnOptions {
            clipboard,
            server_id,
            program_status_tx,
            hook_port,
        } = options;
        let launch_command = launch.command.clone();
        // 只有 Windows 分支会改写 argv
        #[allow(unused_mut)]
        let mut argv = launch
            .command
            .unwrap_or_else(crate::launcher::builtin::default_command);
        if argv.is_empty() || argv[0].is_empty() {
            bail!("empty command");
        }
        // portable-pty 把 argv[0] 塞进 CreateProcessW 的 lpApplicationName,
        // 不会像 Windows Terminal 那样试探带空格的未加引号路径。客户端也可能
        // 把已经拆坏的 argv 发回来,spawn 这一层再粘一次当最后防线。
        #[cfg(windows)]
        {
            argv = crate::launcher::cmdline::glue_unquoted_windows_exe(argv, &|p| {
                std::path::Path::new(p).is_file()
            });
        }
        // 请求的目录不存在就回落到默认,而不是让整个 spawn 失败:profile 里的
        // 目录可能是在另一台机器上写的,为此拒绝开会话是过度反应。
        let cwd = launch
            .cwd
            .map(PathBuf::from)
            .filter(|p| {
                let ok = p.is_dir();
                if !ok {
                    tracing::warn!(session = id, cwd = %p.display(), "请求的启动目录不存在,回落到默认");
                }
                ok
            })
            .or_else(default_cwd);
        tracing::info!(session = id, ?argv, cwd = ?cwd, "spawning session");

        let pty = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .with_context(|| format!("openpty failed for session {id}"))?;

        let mut cmd = CommandBuilder::new(&argv[0]);
        cmd.args(&argv[1..]);
        if let Some(ref cwd) = cwd {
            cmd.cwd(cwd);
            // Git-for-Windows 常把 HOME 设成 /c/Users/...,子进程继承后会把工作目录搞乱
            #[cfg(windows)]
            {
                let home_ok = std::env::var_os("HOME").is_some_and(|h| PathBuf::from(h).is_dir());
                if !home_ok {
                    cmd.env("HOME", cwd);
                }
            }
        }
        // 客户端渲染器统一是 xterm 类(见 clients/web,基于 xterm.js),明确告知
        // shell/应用它能力所及,而不是继承宿主进程的 TERM(可能是别的终端类型
        // 或压根没设置),避免颜色/能力探测出错。
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        if let Some(path) = crate::agent::detect::DetectEnv::current().path {
            cmd.env("PATH", path);
        }
        let has_ssh = std::env::var_os("SSH_CONNECTION").is_some();
        let has_pi_osc52 = std::env::var_os("PI_CLIPBOARD_OSC52").is_some();
        for (k, v) in clipboard_env_overrides(clipboard, has_ssh, has_pi_osc52) {
            cmd.env(k, v);
        }
        // agent 集成的两把钥匙。装进 settings.json 的 hook 里写的是字面量
        // `$GATETERM_SESSION_ID` / `$GATETERM_HOOK_TOKEN`,Claude Code 在 hook 触发时
        // 从**它自己的环境**里插值 —— 而它的环境就是这里给的。于是「这个 agent 属于
        // 哪个托管会话」和「它有没有资格打进来」一次解决,不需要猜进程树。
        //
        // 反过来也成立:在 gateterm 之外启动的 Claude 拿不到这两个变量,hook 照样触发
        // 但没有鉴权头,一律 401 —— 「只管托管会话」这条边界由机制保证。
        cmd.env("GATETERM_SESSION_ID", id.to_string());
        if let Some(sid) = server_id.filter(|s| !s.is_empty()) {
            cmd.env("GATETERM_SERVER_ID", sid);
        }
        cmd.env("GATETERM_HOOK_TOKEN", crate::agent::store::hook_token());
        if hook_port > 0 {
            cmd.env("GATETERM_HOOK_PORT", hook_port.to_string());
        } else {
            cmd.env_remove("GATETERM_HOOK_PORT");
        }

        let mut child = pty
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("spawn {argv:?} in cwd {cwd:?} failed"))?;
        drop(pty.slave);
        let killer = child.clone_killer();
        let mut reader = pty.master.try_clone_reader().context("clone pty reader")?;
        let writer = pty.master.take_writer().context("take pty writer")?;
        let (tx, _) = broadcast::channel(BROADCAST_CAP);

        let session = Arc::new(Session {
            id,
            process_id: child.process_id(),
            created_at: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
            window_size,
            shared: Mutex::new(Shared {
                name,
                manual_name: false,
                launch_command,
                cwd: cwd.as_ref().map(|p| p.to_string_lossy().into_owned()),
                grid: SessionGrid::new(cols, rows),
                buffer: SeqBuffer::new(buffer_cap),
                viewports: HashMap::new(),
                next_ord: 0,
                resize_revision: 0,
                last_resize_seq: 0,
                osc52: Osc52Filter::new(),
            }),
            writer: Mutex::new(Some(writer)),
            master: Mutex::new(Some(pty.master)),
            killer: Mutex::new(killer),
            tx: tx.clone(),
            program_status_tx,
            exited: AtomicBool::new(false),
            next_viewport: AtomicU64::new(1),
            input_owner: AtomicU64::new(0),
            last_input_ms: AtomicU64::new(0),
            last_clipboard: Mutex::new(None),
        });

        let (chunk_tx, chunk_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(BROADCAST_CAP);

        // PTY 排空线程:只执行 reader.read 并送入有界通道,不碰 shared 锁,
        // 防止慢解析或快照竞争反压内核 PTY 缓冲。
        let drain_session_id = session.id;
        std::thread::Builder::new()
            .name(format!("pty-drain-{id}"))
            .spawn(move || {
                let mut buf = [0u8; PTY_READ_BUF_LEN];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => {
                            tracing::debug!(session = drain_session_id, "pty read eof");
                            break;
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            tracing::warn!(session = drain_session_id, error = %e, "pty read ended");
                            break;
                        }
                        Ok(n) => {
                            if chunk_tx.send(buf[..n].to_vec()).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
            .context("spawn pty drain thread")?;

        // VT 解析线程:合并排队切片后单次加锁推进 grid + 环形缓冲 + 广播
        let s = session.clone();
        let parse_handle = std::thread::Builder::new()
            .name(format!("pty-parse-{id}"))
            .spawn(move || {
                #[cfg(windows)]
                let mut prev_was_esc = false;
                while let Ok(first) = chunk_rx.recv() {
                    #[allow(unused_mut)]
                    let mut batch = coalesce_pty_chunks(first, &chunk_rx, COALESCE_PARSE_MAX);
                    #[cfg(windows)]
                    sanitize_conpty_c0(&mut batch, &mut prev_was_esc);
                    s.process_output_batch(batch);
                }
                s.mark_exited();
            })
            .context("spawn pty parse thread")?;

        // Windows ConPTY:子进程退出后读端经常不 EOF。必须另线程 wait,再关掉
        // PTY 才能让读线程结束、会话从 manager 里摘掉。
        let s = session.clone();
        std::thread::spawn(move || {
            match Child::wait(&mut *child) {
                Ok(status) => {
                    tracing::info!(
                        session = s.id,
                        exit_code = status.exit_code(),
                        "child process exited"
                    );
                }
                Err(e) => tracing::warn!(session = s.id, error = %e, "wait on child failed"),
            }
            s.force_close_pty();
            let _ = parse_handle.join();
            s.mark_exited();
        });

        Ok(session)
    }

    #[cfg(test)]
    fn process_output(&self, bytes: &[u8]) {
        self.process_output_batch(bytes.to_vec());
    }

    fn process_output_batch(&self, batch: Vec<u8>) {
        let (replies, copies, program_statuses) = {
            let mut shared = self.shared.lock().unwrap();
            let filtered = shared.osc52.filter_with_replies(&batch);
            if !filtered.bytes.is_empty() {
                shared.grid.advance(&filtered.bytes);
                shared.buffer.append(&filtered.bytes);
                // Publication shares the model lock with resize and snapshot so
                // every subscriber observes the same output/geometry ordering.
                let _ = self.tx.send(SessionOutput::Data {
                    end_seq: shared.buffer.end_seq(),
                    bytes: Bytes::from(filtered.bytes),
                });
                if let Some((seq, title)) = shared.grid.take_title_update() {
                    let _ = self.tx.send(SessionOutput::Title { seq, title });
                }
            }
            let mut replies = Vec::new();
            for reply in filtered.replies {
                replies.extend_from_slice(&reply);
            }
            replies.extend_from_slice(&shared.grid.take_pty_replies());
            (replies, filtered.copies, filtered.program_statuses)
        };
        for text in copies {
            self.deliver_clipboard(text);
        }
        if let Some(tx) = &self.program_status_tx {
            for report in program_statuses {
                let _ = tx.send(SessionProgramEvent::Report {
                    session_id: self.id,
                    report,
                });
            }
        }
        // 必须在释放 grid 锁之后回写,避免和 write_input 锁顺序缠死
        if !replies.is_empty() {
            if let Err(e) = self.write_input(&replies) {
                tracing::warn!(
                    session = self.id,
                    error = %e,
                    "failed to write terminal query reply"
                );
            } else {
                tracing::debug!(
                    session = self.id,
                    bytes = replies.len(),
                    "wrote terminal query reply"
                );
            }
        }
    }

    fn mark_exited(&self) {
        if self.exited.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.tx.send(SessionOutput::Exited);
    }

    fn force_close_pty(&self) {
        if let Some(w) = self.writer.lock().unwrap().take() {
            drop(w);
        }
        if let Some(m) = self.master.lock().unwrap().take() {
            drop(m);
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SessionOutput> {
        self.tx.subscribe()
    }

    pub fn has_exited(&self) -> bool {
        self.exited.load(Ordering::SeqCst)
    }

    pub fn write_input(&self, bytes: &[u8]) -> Result<()> {
        let mut guard = self.writer.lock().unwrap();
        let w = guard.as_mut().context("session pty closed")?;
        w.write_all(bytes).context("write pty input")?;
        w.flush().context("flush pty input")?;
        Ok(())
    }

    /// 记下「这次输入来自哪个 attach」。拖选复制、`/copy`、复制快捷键都是某一端的
    /// 操作直接触发的,所以紧随其后的复制事件就该回到这一端 —— 而不是广播。
    pub fn note_input(&self, attach: u64) {
        self.input_owner.store(attach, Ordering::SeqCst);
        self.last_input_ms.store(monotonic_ms(), Ordering::SeqCst);
    }

    /// 距离最近一次(任一 attach 的)输入过去了多久。从未有过输入时为 `None`。
    pub fn since_last_input(&self) -> Option<Duration> {
        let at = self.last_input_ms.load(Ordering::SeqCst);
        (at != 0).then(|| Duration::from_millis(monotonic_ms().saturating_sub(at)))
    }

    /// Number of human/UI viewports currently attached to this session.
    pub fn attached_clients(&self) -> usize {
        self.shared.lock().unwrap().viewports.len()
    }

    /// Non-intrusive summary of attached UI clients and recency of human input.
    pub fn human_presence(&self) -> HumanPresence {
        HumanPresence {
            attached_clients: self.attached_clients(),
            last_input_secs: self.since_last_input().map(|d| d.as_secs()),
        }
    }

    /// 把一段待复制文本投给剪贴板目标(最近一次输入的 attach)。没有目标就丢弃 ——
    /// 宁可这次没复制上,也不能改掉别人的剪贴板。返回是否真的投递了。
    pub fn deliver_clipboard(&self, text: String) -> bool {
        let target = self.input_owner.load(Ordering::SeqCst);
        if target == 0 {
            tracing::debug!(session = self.id, "clipboard: no input owner, dropping");
            return false;
        }
        if text.is_empty() {
            return false;
        }
        if text.len() > MAX_CLIPBOARD_TEXT {
            tracing::debug!(session = self.id, bytes = text.len(), "clipboard: text too large, dropping");
            return false;
        }
        let text: Arc<str> = Arc::from(text);
        {
            let mut last = self.last_clipboard.lock().unwrap();
            if let Some((t, prev, at)) = last.as_ref()
                && *t == target
                && **prev == *text
                && at.elapsed() < CLIPBOARD_DEDUP
            {
                return false;
            }
            *last = Some((target, text.clone(), Instant::now()));
        }
        tracing::debug!(session = self.id, target, bytes = text.len(), "clipboard: deliver");
        self.tx.send(SessionOutput::Clipboard { target, text }).is_ok()
    }

    /// 记下客户端渲染用的默认前景/背景色,用来应答 OSC 10/11。多个 attach 报的
    /// 颜色不同时以最后一次为准:pty 只有一个,应答也只能有一份。
    pub fn set_default_colors(&self, colors: &TermColors) -> Result<()> {
        let fg = parse_hex_color(&colors.fg).context("bad fg color")?;
        let bg = parse_hex_color(&colors.bg).context("bad bg color")?;
        self.shared.lock().unwrap().grid.set_default_colors(fg, bg);
        Ok(())
    }

    /// 登记一个 attach 的尺寸诉求,返回它在尺寸表里的席位(析构即摘除)。
    pub fn viewport(self: &Arc<Self>, cols: u16, rows: u16) -> Viewport {
        let id = self.next_viewport.fetch_add(1, Ordering::SeqCst);
        let vp = Viewport {
            session: self.clone(),
            id,
        };
        // pty 已经关掉的会话仍然允许 attach:客户端马上会收到 session-exited。
        let _ = vp.set(cols, rows);
        vp
    }

    fn set_viewport(&self, id: u64, cols: u16, rows: u16) -> Result<()> {
        {
            let mut shared = self.shared.lock().unwrap();
            let ord = shared.next_ord;
            shared.next_ord += 1;
            shared.viewports.insert(id, Desired { cols, rows, ord });
        }
        self.apply_size()
    }

    /// 重算权威尺寸并落到 pty + grid。尺寸没变就什么都不做——否则每个客户端的
    /// 每一次 refit 都会给里面的应用来一发 SIGWINCH。变了就广播,所有 attach
    /// 都会收到 `resized`,包括触发这次变化的那一端。
    fn apply_size(&self) -> Result<()> {
        let mut shared = self.shared.lock().unwrap();
        let Some((cols, rows)) = effective_size(self.window_size, &shared.viewports) else {
            return Ok(()); // 没有 attach:保持当前尺寸
        };
        if shared.grid.size() == (cols, rows) {
            return Ok(());
        }
        {
            let guard = self.master.lock().unwrap();
            let master = guard.as_ref().context("session pty closed")?;
            master.resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })?;
        }
        shared.grid.resize(cols, rows);
        shared.resize_revision += 1;
        shared.last_resize_seq = shared.buffer.end_seq();
        let _ = self.tx.send(SessionOutput::Resized {
            cols,
            rows,
            revision: shared.resize_revision,
        });
        Ok(())
    }

    pub fn size(&self) -> (u16, u16) {
        self.shared.lock().unwrap().grid.size()
    }

    pub fn snapshot(&self) -> Snapshot {
        let shared = self.shared.lock().unwrap();
        let (cols, rows) = shared.grid.size();
        Snapshot {
            end_seq: shared.buffer.end_seq(),
            repaint: shared.grid.repaint(),
            cols,
            rows,
            resize_revision: shared.resize_revision,
        }
    }

    /// Capture a non-intrusive plain-text snapshot and `end_seq` under the same lock.
    pub fn plain_text_screen(&self, scrollback_lines: usize) -> ScreenSnapshot {
        let (snap, seq, attached_clients) = {
            let shared = self.shared.lock().unwrap();
            (
                shared.grid.plain_text_snapshot(scrollback_lines),
                shared.buffer.end_seq(),
                shared.viewports.len(),
            )
        };
        let human = HumanPresence {
            attached_clients,
            last_input_secs: self.since_last_input().map(|d| d.as_secs()),
        };
        ScreenSnapshot {
            session_id: self.id,
            cols: snap.cols,
            rows: snap.rows,
            cursor: snap.cursor,
            alt_screen: snap.alt_screen,
            seq,
            exited: self.has_exited(),
            history_available: snap.history_available,
            history_returned: snap.history_returned,
            human,
            text: snap.text,
        }
    }

    pub fn input_modes(&self) -> InputModes {
        self.shared.lock().unwrap().grid.input_modes()
    }

    pub fn end_seq(&self) -> u64 {
        self.shared.lock().unwrap().buffer.end_seq()
    }

    pub fn replay_from(&self, seq: u64) -> Option<(u64, Vec<u8>)> {
        self.replay_snapshot_from(seq)
            .map(|replay| (replay.end_seq, replay.bytes))
    }

    pub(crate) fn replay_snapshot_from(&self, seq: u64) -> Option<Replay> {
        let shared = self.shared.lock().unwrap();
        // Raw bytes cannot reproduce a geometry change within their range.
        // At equality, the byte anchor cannot identify which resize revisions
        // the client applied. A shrink/grow roundtrip can change screen contents
        // without emitting bytes or changing the final dimensions.
        if shared.resize_revision != 0 && seq <= shared.last_resize_seq {
            return None;
        }
        let bytes = shared.buffer.read_from(seq)?;
        let (cols, rows) = shared.grid.size();
        Some(Replay {
            end_seq: shared.buffer.end_seq(),
            bytes,
            cols,
            rows,
            resize_revision: shared.resize_revision,
        })
    }

    pub fn info(&self) -> SessionInfo {
        let shared = self.shared.lock().unwrap();
        let (cols, rows) = shared.grid.size();
        SessionInfo {
            id: self.id,
            name: shared.name.clone(),
            cols,
            rows,
            created_at: self.created_at,
            cwd: shared.cwd.clone(),
        }
    }

    pub fn rename(&self, name: &str) {
        let mut shared = self.shared.lock().unwrap();
        shared.name = name.to_string();
        shared.manual_name = true;
    }

    /// Update the session name from an automatic source unless a manual rename has locked it.
    pub fn auto_rename(&self, name: &str) -> bool {
        let mut shared = self.shared.lock().unwrap();
        if shared.manual_name || name.is_empty() || shared.name == name {
            return false;
        }
        shared.name = name.to_string();
        true
    }

    pub fn is_manually_renamed(&self) -> bool {
        self.shared.lock().unwrap().manual_name
    }

    pub fn set_manual_name(&self, locked: bool) {
        self.shared.lock().unwrap().manual_name = locked;
    }

    pub fn set_launch_command(&self, command: Option<Vec<String>>) {
        self.shared.lock().unwrap().launch_command = command;
    }

    pub fn launch_snapshot(&self) -> SessionLaunchSnapshot {
        let shared = self.shared.lock().unwrap();
        SessionLaunchSnapshot {
            id: self.id,
            name: shared.name.clone(),
            manual_name: shared.manual_name,
            launch_command: shared.launch_command.clone(),
            cwd: shared.cwd.clone(),
        }
    }

    pub fn terminal_title_state(&self) -> Option<TitleState> {
        self.shared.lock().unwrap().grid.current_title_state()
    }

    pub fn kill(&self) {
        // portable-pty 0.9 的 WinChildKiller 把 TerminateProcess 成功/失败弄反了,
        // 返回值不可信;真正拆会话靠关 PTY + wait 线程。
        if let Err(e) = self.killer.lock().unwrap().kill() {
            tracing::debug!(session = self.id, error = %e, "child kill returned error");
        }
        tracing::info!(session = self.id, "kill requested");
        self.force_close_pty();
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    struct Master(Mutex<PtySize>);

    impl MasterPty for Master {
        fn resize(&self, size: PtySize) -> Result<()> {
            *self.0.lock().unwrap() = size;
            Ok(())
        }

        fn get_size(&self) -> Result<PtySize> {
            Ok(*self.0.lock().unwrap())
        }

        fn try_clone_reader(&self) -> Result<Box<dyn Read + Send>> {
            Ok(Box::new(std::io::empty()))
        }

        fn take_writer(&self) -> Result<Box<dyn Write + Send>> {
            Ok(Box::new(std::io::sink()))
        }

        #[cfg(unix)]
        fn process_group_leader(&self) -> Option<i32> {
            None
        }
        #[cfg(unix)]
        fn as_raw_fd(&self) -> Option<i32> {
            None
        }
        #[cfg(unix)]
        fn tty_name(&self) -> Option<PathBuf> {
            None
        }
    }

    #[derive(Debug)]
    struct Killer;

    impl ChildKiller for Killer {
        fn kill(&mut self) -> std::io::Result<()> {
            Ok(())
        }
        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(Killer)
        }
    }

    fn session_with_program_status_tx(
        program_status_tx: Option<broadcast::Sender<SessionProgramEvent>>,
    ) -> Arc<Session> {
        let (tx, _) = broadcast::channel(BROADCAST_CAP);
        Arc::new(Session {
            id: 1,
            process_id: None,
            created_at: 0,
            window_size: WindowSize::Latest,
            shared: Mutex::new(Shared {
                name: "test".into(),
                manual_name: false,
                launch_command: None,
                cwd: None,
                grid: SessionGrid::new(80, 24),
                buffer: SeqBuffer::new(1 << 20),
                viewports: HashMap::new(),
                next_ord: 0,
                resize_revision: 0,
                last_resize_seq: 0,
                osc52: Osc52Filter::new(),
            }),
            writer: Mutex::new(Some(Box::new(std::io::sink()))),
            master: Mutex::new(Some(Box::new(Master(Mutex::new(PtySize::default()))))),
            killer: Mutex::new(Box::new(Killer)),
            tx,
            program_status_tx,
            exited: AtomicBool::new(false),
            next_viewport: AtomicU64::new(1),
            input_owner: AtomicU64::new(0),
            last_input_ms: AtomicU64::new(0),
            last_clipboard: Mutex::new(None),
        })
    }

    pub(crate) fn session() -> Arc<Session> {
        session_with_program_status_tx(None)
    }

    pub(crate) fn session_with_program_status(
    ) -> (Arc<Session>, broadcast::Receiver<SessionProgramEvent>) {
        let (program_status_tx, program_status_rx) = broadcast::channel(BROADCAST_CAP);
        (
            session_with_program_status_tx(Some(program_status_tx)),
            program_status_rx,
        )
    }

    pub(crate) fn output(session: &Session, bytes: &[u8]) {
        session.process_output(bytes);
    }

    pub(crate) fn mark_exited(session: &Session) {
        session.mark_exited();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_queued_pty_chunks_up_to_cap_without_dropping_tail() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(256);
        for _ in 0..10 {
            tx.send(vec![b'a'; 1024]).unwrap();
        }
        drop(tx);
        let first = rx.recv().unwrap();
        let batch = coalesce_pty_chunks(first, &rx, 4096);
        assert_eq!(batch.len(), 4096);
        let second = rx.recv().unwrap();
        let batch2 = coalesce_pty_chunks(second, &rx, 4096);
        assert_eq!(batch2.len(), 4096);
        let third = rx.recv().unwrap();
        let batch3 = coalesce_pty_chunks(third, &rx, 4096);
        assert_eq!(batch3.len(), 2048);
        assert!(rx.recv().is_err());
    }

    #[test]
    fn output_is_published_before_a_blocked_query_reply_and_subsequent_resize() {
        use std::sync::mpsc;
        use std::time::Duration;

        struct GateWriter {
            entered: mpsc::Sender<Vec<u8>>,
            release: mpsc::Receiver<()>,
        }

        impl Write for GateWriter {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.entered.send(bytes.to_vec()).unwrap();
                self.release.recv().unwrap();
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let session = test_support::session();
        let mut rx = session.subscribe();
        let (entered, waiting) = mpsc::channel();
        let (release, released) = mpsc::channel();
        *session.writer.lock().unwrap() = Some(Box::new(GateWriter {
            entered,
            release: released,
        }));
        let reader = session.clone();
        let thread = std::thread::spawn(move || reader.process_output(b"before\x1b[6nafter"));
        let reply = waiting
            .recv_timeout(Duration::from_secs(5))
            .expect("query reply writer was not entered");
        // A blocked query reply must leave the model lock available to resizing.
        let viewport = session.viewport(100, 30);
        let snapshot = session.snapshot();
        release.send(()).unwrap();
        thread.join().unwrap();

        assert_eq!(reply, b"\x1b[1;7R");
        assert_eq!((snapshot.cols, snapshot.rows), (100, 30));
        assert!(matches!(
            rx.try_recv().unwrap(),
            SessionOutput::Data { end_seq: 15, .. }
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            SessionOutput::Resized {
                cols: 100,
                rows: 30,
                ..
            }
        ));
        drop(viewport);
    }

    #[test]
    fn raw_replay_crossing_a_resize_requires_snapshot_recovery() {
        let session = test_support::session();
        session.process_output(b"before");
        let viewport = session.viewport(100, 30);
        session.process_output(b"after");
        assert!(
            session.replay_from(0).is_none(),
            "raw bytes cannot recreate a resize within the replay range"
        );
        assert!(session.replay_from(6).is_none());
        assert_eq!(session.replay_from(7).unwrap(), (11, b"fter".to_vec()));
        drop(viewport);
    }

    #[test]
    fn replay_at_resize_anchor_requires_snapshot_after_no_output_resize_roundtrip() {
        let session = test_support::session();
        let viewport = session.viewport(80, 24);
        session.process_output(b"\x1b[?1049h\x1b[23;1Hrow23\x1b[24;1Hrow24");
        let seq = session.snapshot().end_seq;
        viewport.set(80, 5).unwrap();
        viewport.set(80, 24).unwrap();
        assert_eq!(session.size(), (80, 24));
        assert_eq!(session.snapshot().end_seq, seq);
        assert!(
            session.replay_from(seq).is_none(),
            "byte progress cannot identify which resize revisions the client applied"
        );
        drop(viewport);
    }

    #[test]
    fn osc52_is_stripped_from_replay_and_sent_only_to_the_input_owner() {
        let session = test_support::session();
        let a = session.viewport(80, 24);
        let b = session.viewport(80, 24);
        let mut rx = session.subscribe();

        // 还没有任何人输入:不投递,也不进字节流
        session.process_output(b"x\x1b]52;c;aGk=\x07y");
        assert!(matches!(
            rx.try_recv().unwrap(),
            SessionOutput::Data { ref bytes, .. } if &bytes[..] == b"xy"
        ));
        assert!(rx.try_recv().is_err(), "no owner → no clipboard event");

        session.note_input(b.id());
        session.process_output(b"\x1b]52;c;aGVsbG8=\x1b\\");
        match rx.try_recv().unwrap() {
            SessionOutput::Clipboard { target, text } => {
                assert_eq!(target, b.id());
                assert_eq!(&*text, "hello");
            }
            other => panic!("expected clipboard, got {other:?}"),
        }
        assert!(rx.try_recv().is_err(), "a pure OSC 52 batch must not publish empty data");
        assert_eq!(session.replay_from(0).unwrap().1, b"xy".to_vec());

        // 同一文本紧接着再来一次(OSC 52 + 系统剪贴板双路):去重
        assert!(!session.deliver_clipboard("hello".into()));

        // 目标走掉之后不再投递,不会退而求其次发给 a
        drop(b);
        assert!(!session.deliver_clipboard("again".into()));
        session.note_input(a.id());
        assert!(session.deliver_clipboard("again".into()));
        drop(a);
    }

    #[test]
    fn default_cwd_is_existing_dir() {
        let cwd = default_cwd().expect("should resolve a cwd");
        assert!(cwd.is_dir(), "{cwd:?} is not a directory");
        #[cfg(windows)]
        {
            let s = cwd.to_string_lossy();
            assert!(
                !s.starts_with('/') || s.chars().nth(1) == Some(':'),
                "Windows cwd must be a Win32 path, got {s}"
            );
        }
    }

    #[test]
    fn empty_command_is_rejected() {
        let launch = Launch {
            command: Some(vec![]),
            cwd: None,
        };
        let spawn = Session::spawn(1, "t".into(), 80, 24, launch, 64, WindowSize::default());
        let err = match spawn {
            Ok(_) => panic!("empty command should fail"),
            Err(e) => e,
        };
        assert!(err.to_string().contains("empty command"), "{err}");
    }

    /// Git for Windows 写进 WT 的 commandline 不带引号,切分后是
    /// `["C:\Program", "Files\Git\bin\bash.exe", "-li"]`。spawn 必须把它粘回去,
    /// 否则 CreateProcessW 去找一个叫 `C:\Program` 的文件。
    #[cfg(windows)]
    #[test]
    fn spawn_glues_unquoted_git_bash_path() {
        let bash = r"C:\Program Files\Git\bin\bash.exe";
        if !std::path::Path::new(bash).is_file() {
            return;
        }
        let launch = Launch {
            command: Some(vec![
                r"C:\Program".into(),
                r"Files\Git\bin\bash.exe".into(),
                "-lc".into(),
                "exit 0".into(),
            ]),
            cwd: None,
        };
        let session = Session::spawn(1, "t".into(), 80, 24, launch, 64, WindowSize::default())
            .expect("unquoted Git Bash path must be glued before CreateProcessW");
        session.kill();
    }

    /// 不存在的 cwd 不该让 spawn 失败 —— profile 里的目录可能来自另一台机器。
    #[test]
    fn nonexistent_cwd_falls_back_instead_of_failing() {
        let launch = Launch {
            command: None,
            cwd: Some("/definitely/not/a/real/dir/for/gateterm".into()),
        };
        let session = Session::spawn(1, "t".into(), 80, 24, launch, 64, WindowSize::default())
            .expect("spawn should survive a bad cwd");
        session.kill();
    }

    /// 按 attach 顺序建表:ord 就是数组下标,Latest 取最后一个。
    fn viewports(sizes: &[(u16, u16)]) -> HashMap<u64, Desired> {
        sizes
            .iter()
            .enumerate()
            .map(|(i, &(cols, rows))| {
                (
                    i as u64,
                    Desired {
                        cols,
                        rows,
                        ord: i as u64,
                    },
                )
            })
            .collect()
    }

    #[test]
    fn no_viewport_keeps_current_size() {
        assert_eq!(effective_size(WindowSize::Smallest, &viewports(&[])), None);
    }

    #[test]
    fn smallest_takes_the_min_of_each_dimension_independently() {
        // 宽的那个矮、窄的那个高:两个维度分别取最小,谁都不会被截断。
        let vps = viewports(&[(120, 24), (80, 40)]);
        assert_eq!(effective_size(WindowSize::Smallest, &vps), Some((80, 24)));
        assert_eq!(effective_size(WindowSize::Largest, &vps), Some((120, 40)));
        assert_eq!(effective_size(WindowSize::Latest, &vps), Some((80, 40)));
    }

    #[test]
    fn extreme_report_is_clamped_to_the_floor() {
        let vps = viewports(&[(120, 40), (1, 1)]);
        assert_eq!(
            effective_size(WindowSize::Smallest, &vps),
            Some((MIN_COLS, MIN_ROWS))
        );
    }

    #[test]
    fn sanitize_conpty_c0_replaces_bare_so_si_and_preserves_esc_prefixed() {
        let mut prev_esc = false;
        let mut chunk1 = b"A\x0eB\x0fC\x1b".to_vec();
        sanitize_conpty_c0(&mut chunk1, &mut prev_esc);
        assert_eq!(&chunk1, b"A B C\x1b");
        assert!(prev_esc);

        // Immediately following ESC in next chunk must NOT be replaced
        let mut chunk2 = b"\x0eD\x0f".to_vec();
        sanitize_conpty_c0(&mut chunk2, &mut prev_esc);
        assert_eq!(&chunk2, b"\x0eD ");
        assert!(!prev_esc);
    }

    #[test]
    fn plain_text_screen_reads_seq_and_grid_without_intrusive_side_effects() {
        let session = test_support::session();
        session.process_output(b"hello\r\n\x1b[?1h\x1b[?2004h\x1b[>4;1m");

        let seq = session.end_seq();
        assert!(seq > 0);
        assert_eq!(
            session.input_modes(),
            InputModes {
                app_cursor: true,
                modify_other_keys: 1,
                bracketed_paste: true,
            }
        );

        let snap = session.plain_text_screen(0);
        assert_eq!(snap.session_id, session.id);
        assert_eq!((snap.cols, snap.rows), (80, 24));
        assert_eq!(snap.seq, seq);
        assert!(!snap.exited);
        assert!(!snap.alt_screen);
        assert_eq!(snap.cursor, super::super::grid::CursorPos { row: 1, col: 0 });
        assert_eq!(snap.text, "hello\n");

        // Non-intrusive invariant: no Viewport registered, no note_input, no default_colors mutated.
        assert!(session.shared.lock().unwrap().viewports.is_empty());
        assert!(session.since_last_input().is_none());
        session.process_output(b"\x1b]11;?\x1b\\");
        assert!(session.shared.lock().unwrap().grid.take_pty_replies().is_empty());

        let vp = session.viewport(100, 30);
        let resized_snap = session.plain_text_screen(0);
        assert_eq!((resized_snap.cols, resized_snap.rows), (100, 30));
        assert_eq!(session.shared.lock().unwrap().viewports.len(), 1);
        drop(vp);

        session.mark_exited();
        assert!(session.plain_text_screen(0).exited);
    }

    #[test]
    fn clipboard_env_overrides_respects_config_and_existing_host_vars() {
        let all = clipboard_env_overrides(
            ClipboardConfig {
                host_watch: true,
                osc52_env: true,
            },
            false,
            false,
        );
        assert_eq!(
            all,
            vec![
                ("PI_CLIPBOARD_OSC52", "1"),
                ("SSH_CONNECTION", "127.0.0.1 0 127.0.0.1 0")
            ]
        );

        let no_ssh = clipboard_env_overrides(
            ClipboardConfig {
                host_watch: true,
                osc52_env: false,
            },
            false,
            false,
        );
        assert_eq!(no_ssh, vec![("PI_CLIPBOARD_OSC52", "1")]);

        // Review Focus #1: do not overwrite inherited host SSH_CONNECTION or PI_CLIPBOARD_OSC52.
        let inherited = clipboard_env_overrides(
            ClipboardConfig {
                host_watch: true,
                osc52_env: true,
            },
            true,
            true,
        );
        assert!(inherited.is_empty());

        let only_ssh = clipboard_env_overrides(
            ClipboardConfig {
                host_watch: true,
                osc52_env: true,
            },
            false,
            true,
        );
        assert_eq!(only_ssh, vec![("SSH_CONNECTION", "127.0.0.1 0 127.0.0.1 0")]);

        let only_pi = clipboard_env_overrides(
            ClipboardConfig {
                host_watch: true,
                osc52_env: true,
            },
            true,
            false,
        );
        assert_eq!(only_pi, vec![("PI_CLIPBOARD_OSC52", "1")]);
    }

    #[test]
    fn default_clipboard_env_skips_ssh_connection_on_windows() {
        let vars = clipboard_env_overrides(ClipboardConfig::default(), false, false);
        let has_ssh = vars.iter().any(|(k, _)| *k == "SSH_CONNECTION");
        assert_eq!(has_ssh, !cfg!(windows));
        assert!(vars.contains(&("PI_CLIPBOARD_OSC52", "1")));
    }

    #[test]
    fn osc5522_writes_replies_to_pty_in_order_and_routes_clipboard_to_owner() {
        struct CaptureWriter(Arc<Mutex<Vec<u8>>>);
        impl Write for CaptureWriter {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let session = test_support::session();
        let written = Arc::new(Mutex::new(Vec::new()));
        *session.writer.lock().unwrap() = Some(Box::new(CaptureWriter(written.clone())));

        let a = session.viewport(80, 24);
        let b = session.viewport(80, 24);
        let mut rx = session.subscribe();

        session.note_input(b.id());
        // Write followed by read followed by trailing DSR sentinel in a single batch
        session.process_output(
            b"hi\x1b]5522;type=write:id=k1\x1b\\\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;aGVsbG8=\x1b\\\x1b]5522;type=wdata\x1b\\\x1b]5522;type=read:id=r1;dGV4dC9wbGFpbg==\x1b\\\x1b[6n",
        );

        assert!(matches!(
            rx.try_recv().unwrap(),
            SessionOutput::Data { ref bytes, .. } if &bytes[..] == b"hi\x1b[6n"
        ));
        match rx.try_recv().unwrap() {
            SessionOutput::Clipboard { target, text } => {
                assert_eq!(target, b.id());
                assert_eq!(&*text, "hello");
            }
            other => panic!("expected clipboard, got {other:?}"),
        }
        assert!(rx.try_recv().is_err());

        let replies = written.lock().unwrap().clone();
        assert_eq!(
            replies,
            b"\x1b]5522;type=write:status=DONE:id=k1\x1b\\\x1b]5522;type=read:status=EPERM:id=r1\x1b\\\x1b[1;3R"
        );

        drop(a);
        drop(b);
    }

    #[test]
    fn auto_rename_respects_manual_rename_lock() {
        let session = test_support::session();
        session.shared.lock().unwrap().name = "PowerShell".into();

        assert!(!session.is_manually_renamed());
        assert!(session.auto_rename("Fix bug"));
        assert_eq!(session.info().name, "Fix bug");
        assert!(!session.is_manually_renamed());

        assert!(!session.auto_rename("Fix bug"));
        assert!(!session.auto_rename(""));
        assert_eq!(session.info().name, "Fix bug");

        session.rename("My Custom Tab");
        assert!(session.is_manually_renamed());
        assert_eq!(session.info().name, "My Custom Tab");

        assert!(!session.auto_rename("Other Title"));
        assert_eq!(session.info().name, "My Custom Tab");
    }

    #[test]
    fn process_output_emits_session_output_title_and_updates_title_state() {
        let session = test_support::session();
        let mut rx = session.subscribe();
        assert!(session.terminal_title_state().is_none());

        session.process_output(b"\x1b]2;Refactor auth\x07");

        assert!(matches!(
            rx.try_recv().unwrap(),
            SessionOutput::Data { .. }
        ));
        match rx.try_recv().unwrap() {
            SessionOutput::Title { seq, title } => {
                assert_eq!(seq, 1);
                assert_eq!(title.as_deref(), Some("Refactor auth"));
            }
            other => panic!("expected SessionOutput::Title, got {other:?}"),
        }
        assert!(rx.try_recv().is_err());

        let state = session
            .terminal_title_state()
            .expect("terminal_title_state should be populated");
        assert_eq!(state.seq, 1);
        assert_eq!(state.title.as_deref(), Some("Refactor auth"));
    }

    #[test]
    fn human_presence_tracks_attached_viewports_and_input_without_mcp_interference() {
        let session = test_support::session();
        assert_eq!(session.attached_clients(), 0);
        assert_eq!(
            session.human_presence(),
            HumanPresence {
                attached_clients: 0,
                last_input_secs: None,
            }
        );
        let snap0 = session.plain_text_screen(0);
        assert_eq!(
            snap0.human,
            HumanPresence {
                attached_clients: 0,
                last_input_secs: None,
            }
        );

        let vp1 = session.viewport(100, 30);
        let vp2 = session.viewport(120, 40);
        assert_eq!(session.attached_clients(), 2);
        assert_eq!(session.plain_text_screen(0).human.attached_clients, 2);

        session.note_input(vp1.id());
        let snap_after_input = session.plain_text_screen(0);
        assert_eq!(snap_after_input.human.attached_clients, 2);
        assert!(snap_after_input.human.last_input_secs.is_some());

        drop(vp1);
        drop(vp2);
        let snap_detached = session.plain_text_screen(0);
        assert_eq!(snap_detached.human.attached_clients, 0);
        // Recent human input timestamp persists after detach so agents can see recent activity.
        assert!(snap_detached.human.last_input_secs.is_some());
    }

    #[test]
    fn high_throughput_output_does_not_drop_osc7501_and_strips_from_replay() {
        use super::super::osc52::ProgramState;

        let (session, mut program_status_rx) = test_support::session_with_program_status();
        let mut output_rx = session.subscribe();

        for i in 0..512 {
            session.process_output(format!("chunk-{i}\r\n").as_bytes());
        }
        session.process_output(b"\x1b]7501;state=done:app=cargo\x07");

        assert!(matches!(
            output_rx.try_recv(),
            Err(broadcast::error::TryRecvError::Lagged(_))
        ));

        match program_status_rx.try_recv().unwrap() {
            SessionProgramEvent::Report { session_id, report } => {
                assert_eq!(session_id, session.id);
                assert_eq!(report.state, ProgramState::Done);
                assert_eq!(report.app.as_deref(), Some("cargo"));
            }
            other => panic!("expected SessionProgramEvent::Report, got {other:?}"),
        }

        let replay = session
            .replay_snapshot_from(0)
            .expect("replay snapshot should be available");
        assert!(
            !replay.bytes.windows(4).any(|w| w == b"7501"),
            "OSC 7501 bytes must be stripped from replay buffer"
        );
    }

    #[test]
    fn osc7501_probe_writes_reply_back_to_pty() {
        struct CaptureWriter(Arc<Mutex<Vec<u8>>>);
        impl Write for CaptureWriter {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let session = test_support::session();
        let written = Arc::new(Mutex::new(Vec::new()));
        *session.writer.lock().unwrap() = Some(Box::new(CaptureWriter(written.clone())));

        session.process_output(b"\x1b]7501;?\x07");

        let replies = written.lock().unwrap().clone();
        assert_eq!(replies, b"\x1b]7501;?\x1b\\");
    }
}

/// Windows ConPTY 对裸 `0x0E` (SO) / `0x0F` (SI) 会按 CP437 图形字符推进 1 列光标,
/// 而标准 VT 解析器 (`vte` / `alacritty_terminal` / `xterm.js`) 将其视为 0 宽度的字符集切换控制码,
/// 从而产生 1 列光标漂移。将非 `ESC` 前导的裸 `0x0E` / `0x0F` 替换为空格 `0x20`。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn sanitize_conpty_c0(buf: &mut [u8], prev_was_esc: &mut bool) {
    for b in buf.iter_mut() {
        let raw = *b;
        if (raw == 0x0E || raw == 0x0F) && !*prev_was_esc {
            *b = b' ';
        }
        *prev_was_esc = raw == 0x1B;
    }
}
