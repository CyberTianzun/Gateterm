//! agent 会话表:内存态,不落盘。
//!
//! server 重启后,下一个 hook 事件就会把会话重建出来;丢掉的只是历史,而历史不是
//! 这个功能的目标。
//!
//! **任何事件都能惰性创建会话**,不假设 `SessionStart` 一定先到 —— Task 3 的端到端
//! 里就观察到过 `-p` 模式下第一个到达的是 `UserPromptSubmit`。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::session::osc52::{Osc7501Report, ProgramState};
use gateterm_protocol::{AgentState, ServerMsg};
use serde::Serialize;

/// hook 密钥。
///
/// 写进 `settings.json` 的是字面量 `$GATETERM_HOOK_TOKEN`,插值发生在 hook 触发的那一刻,
/// 取自 agent 进程的环境,而那份环境是 gateterm 在 spawn 这个会话时给的。
///
/// 顺带一个恰好正确的副作用:**环境变量就是能力本身**。在 gateterm 之外启动的
/// agent 拿不到这个变量,hook 照样触发,但没有 `Authorization` 头 —— 安静收下、什么都不做。
/// 「只管托管会话」这条边界由机制保证,不需要额外的判别逻辑。
///
/// **为什么要落盘**(见 [`init_hook_token`]):本来「会话与 server 同生共死,不存在老会话
/// 拿着旧密钥」,但 Codex 打破了这个前提 —— 它的 TUI 把会话交给一个常驻的共享守护进程
/// (`codex app-server --managed-daemon`),hook 由守护进程执行,用的是**第一次拉起它的
/// 那个终端**的环境。server 一重启就换密钥的话,守护进程手里的永远是旧的,所有事件被
/// 静默丢弃,只能杀掉守护进程重来。
///
/// 优先级:同名环境变量(运维 / 端到端测试固定它) > 入口初始化时读到或生成的文件 >
/// 进程内随机值。没人调 [`init_hook_token`] 时(库的使用方、测试)就是最后一种,不碰磁盘。
pub fn hook_token() -> &'static str {
    HOOK_TOKEN.get_or_init(|| env_hook_token().unwrap_or_else(random_hook_token))
}

static HOOK_TOKEN: OnceLock<String> = OnceLock::new();

/// 入口(`gateterm-server` / desktop)启动时调一次,让密钥跨重启保持不变。
///
/// 必须在第一次 spawn 会话之前调;之后再调不改变已经定下的值。读写失败就退回进程内
/// 随机值并打一条警告 —— 密钥只关乎 hook,不能因为它让整个服务起不来。
pub fn init_hook_token(path: Option<&std::path::Path>) -> &'static str {
    HOOK_TOKEN.get_or_init(|| {
        if let Some(t) = env_hook_token() {
            return t;
        }
        match path.map(load_or_create_hook_token) {
            Some(Ok(t)) => t,
            Some(Err(e)) => {
                tracing::warn!(error = %e, "hook 密钥读写失败,本次用临时值(重启后 Codex 守护进程里的会失效)");
                random_hook_token()
            }
            None => random_hook_token(),
        }
    })
}

/// 和备份放在一起:gateterm 自己的配置目录。
pub fn default_hook_token_path() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("", "", "gateterm").map(|d| d.config_dir().join("hook-token"))
}

fn env_hook_token() -> Option<String> {
    std::env::var("GATETERM_HOOK_TOKEN")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn random_hook_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// 读已有的密钥;没有(或内容不像密钥)就生成一个写进去,权限 0600。
///
/// 用 `create_new` 写:desktop 和独立 server 同时首次启动时,后到的那个读先到的写好的值,
/// 两边最终一致。内容坏了(空、带空白、太短)视为没有,覆盖重写。
pub fn load_or_create_hook_token(path: &std::path::Path) -> std::io::Result<String> {
    if let Some(t) = read_hook_token(path)? {
        return Ok(t);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let token = random_hook_token();
    let _ = std::fs::remove_file(path); // 坏内容;不存在时这里本来就会失败
    match write_new_private(path, &token) {
        Ok(()) => Ok(token),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            read_hook_token(path)?.ok_or_else(|| std::io::Error::other("hook 密钥文件内容无效"))
        }
        Err(e) => Err(e),
    }
}

pub(crate) fn read_hook_token(path: &std::path::Path) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(t) => {
            let t = t.trim();
            let valid = t.len() >= 16 && t.chars().all(|c| c.is_ascii_alphanumeric());
            Ok(valid.then(|| t.to_string()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn write_new_private(path: &std::path::Path, token: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(token.as_bytes())?;
    f.sync_all()
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// adapter 把 agent 方言的 hook payload 归一化成这个。
#[derive(Debug, Clone, Default)]
pub struct Update {
    /// `None` 表示这个事件不改变状态(例如纯信息类事件)
    pub state: Option<AgentState>,
    pub detail: Option<String>,
    pub cwd: Option<String>,
    pub title: Option<String>,
    /// agent 自己写的对话记录在哪。**每个 hook 事件都带着它**,存下来是聊天视图
    /// 的地基(见 `transcript` 模块)。
    ///
    /// 原样发给客户端:它由 `cwd` + 会话 id 推导而来,而这两样客户端本来就有,
    /// 所以没有泄漏新东西;客户端只把它当「有没有」的信号用。
    pub transcript: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentSession {
    pub agent_id: String,
    pub agent_session_id: String,
    pub session: Option<u64>,
    pub state: AgentState,
    pub detail: Option<String>,
    pub cwd: Option<String>,
    pub title: Option<String>,
    /// agent 自己写的对话记录在哪。**每个 hook 事件都带着它**,存下来是聊天视图
    /// 的地基(见 `transcript` 模块)。
    ///
    /// 原样发给客户端:它由 `cwd` + 会话 id 推导而来,而这两样客户端本来就有,
    /// 所以没有泄漏新东西;客户端只把它当「有没有」的信号用。
    pub transcript: Option<String>,
    /// 这家 agent 的对话记录能不能读。客户端据此在同一个托管会话里**优先挑读得了的
    /// 那个** —— 一个会话里先后跑过两家 agent 是常事,按状态优先级挑出来的那个未必
    /// 是能看聊天的那个。
    pub supports_transcript: bool,
    /// 有值 = 正在等人回答。Task 6 接上阻塞式决策后由它填。
    pub pending: Option<String>,
    pub updated_at: u64,
    /// 用户「知道了」的时刻。清理的空闲基准取 `max(updated_at, acked_at)` ——
    /// 否则用户刚看过一眼的会话会因为「很久没有新事件」被扫掉。
    pub acked_at: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub unread_done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    #[serde(skip)]
    pub(crate) process: Option<super::process::Identity>,
    #[serde(skip)]
    pub(crate) revision: u64,
}

impl AgentSession {
    pub fn to_msg(&self) -> ServerMsg {
        ServerMsg::AgentEvent {
            agent_id: self.agent_id.clone(),
            agent_session_id: self.agent_session_id.clone(),
            session: self.session,
            state: self.state,
            pending: self.pending.clone(),
            detail: self.detail.clone(),
            unread_done: self.unread_done,
            progress: self.progress,
        }
    }
}

/// 用户对一个挂起请求的答复。
///
/// `NoDecision` 不是「拒绝」:它表示我们不替用户做决定,让 agent 回落到它自己终端里
/// 的审批流程。超时、没人连着、客户端断开,都走这条 —— **宁可不作决定,也不代替
/// 用户 allow 或 deny**。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow {
        message: Option<String>,
        /// 改写后的工具入参,原样回传给 agent。
        ///
        /// 这是**回答选择题**的机制:`AskUserQuestion` 这类工具走的也是
        /// `PermissionRequest` 通道,答案不是 allow/deny,而是「放行,并且把用户选的
        /// 答案填进入参里」。参见 `claude_code::render`。
        updated_input: Option<serde_json::Value>,
    },
    Deny {
        message: Option<String>,
    },
    NoDecision,
}

/// 一个正在等人回答的请求。
#[derive(Debug, Clone, Serialize)]
pub struct PendingRequest {
    pub id: String,
    pub agent_id: String,
    pub agent_session_id: String,
    pub session: Option<u64>,
    pub tool_name: Option<String>,
    /// 工具入参。可能很长(命令原文),客户端自己决定怎么截断展示。
    pub tool_input: serde_json::Value,
    pub created_at: u64,
    /// 什么时候作废(unix 秒)。**必须由服务端算好给出去** —— 超时长度是服务端配置,
    /// 客户端不知道也不该猜;而「我还有多久」正是决定要不要现在处理的关键信息。
    pub expires_at: u64,
}

struct PendingEntry {
    meta: PendingRequest,
    tx: Option<tokio::sync::oneshot::Sender<Decision>>,
    /// 已经有人答过了。留着这个标记(而不是直接删)是为了让第二次回答拿到 409
    /// 而不是 404 —— 「重复提交」和「这个请求根本不存在」对客户端是两件事。
    answered: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AnswerResult {
    Ok,
    NotFound,
    AlreadyAnswered,
}

/// 记住最近答过的 id 有多少个。
///
/// 为什么需要它:用户答完之后,挂在 socket 上的那个 handler 立刻醒来、写响应、
/// Drop guard 摘掉条目 —— 这中间只有微秒级的窗口。没有这份记录的话,客户端因为
/// 网络抖动重试一次,拿到的会是 404「这个请求根本不存在」,而事实是「你已经答过了」。
/// 这两件事对客户端不是一回事,不能混成同一个码。
const ANSWERED_MEMORY: usize = 64;
const RETIRED_PROCESS_MEMORY: usize = 64;
/// Synthetic OSC 7501 session ID prefix: per-terminal key is `osc7501-{session_id}`.
pub const OSC7501_SESSION_ID_PREFIX: &str = "osc7501-";
const MAX_PROGRAM_TASKS_PER_SESSION: usize = 32;

pub fn osc7501_agent_session_id(session_id: u64) -> String {
    format!("{OSC7501_SESSION_ID_PREFIX}{session_id}")
}

#[derive(Debug, Clone)]
pub struct HookApplyOutcome {
    pub snapshot: AgentSession,
    pub events: Vec<ServerMsg>,
}

#[derive(Debug, Clone, Default)]
pub struct ProgramStatusOutcome {
    pub events: Vec<ServerMsg>,
    pub turn_completed: Option<(u64, String, String)>,
}

#[derive(Debug, Clone)]
struct ProgramTask {
    state: ProgramState,
    app: Option<String>,
    kind: Option<String>,
    msg: Option<String>,
    progress: Option<u8>,
    unread_done: bool,
    updated_at: u64,
    acked_at: u64,
    expires_at: Option<u64>,
    seq: u64,
}

#[derive(Debug, Default)]
struct SessionProgramTable {
    tasks: HashMap<String, ProgramTask>,
    last_projected: Option<AgentSession>,
    last_aggregated_done: bool,
}

fn normalize_program_app(app: Option<&str>) -> String {
    let Some(raw) = app.map(str::trim).filter(|s| !s.is_empty()) else {
        return "program".to_string();
    };
    let lower = raw.to_ascii_lowercase();
    for adapter in crate::agent::registry() {
        if adapter.id() == lower {
            return adapter.id().to_string();
        }
        if adapter
            .resume_spec()
            .is_some_and(|spec| spec.cli.eq_ignore_ascii_case(&lower))
        {
            return adapter.id().to_string();
        }
        if adapter.name().to_ascii_lowercase().replace(' ', "-") == lower {
            return adapter.id().to_string();
        }
        if let Some(stem) = lower.strip_suffix("-cli")
            && (adapter.id() == stem
                || adapter
                    .resume_spec()
                    .is_some_and(|spec| spec.cli.eq_ignore_ascii_case(stem)))
        {
            return adapter.id().to_string();
        }
    }
    lower
}

fn format_program_detail(task: &ProgramTask) -> Option<String> {
    if let Some(msg) = task.msg.as_deref().filter(|s| !s.is_empty()) {
        return Some(msg.to_string());
    }
    if task.state == ProgramState::Blocked
        && let Some(kind) = task.kind.as_deref().filter(|s| !s.is_empty())
    {
        return Some(match kind.to_ascii_lowercase().as_str() {
            "permission" => "permission_prompt".to_string(),
            "question" => "agent_needs_input".to_string(),
            "auth" => "auth".to_string(),
            _ => kind.to_string(),
        });
    }
    None
}

fn map_program_state(state: ProgramState) -> AgentState {
    match state {
        ProgramState::Idle | ProgramState::Done => AgentState::Idle,
        ProgramState::Working => AgentState::Working,
        ProgramState::Blocked => AgentState::Waiting,
        ProgramState::Error => AgentState::Error,
        ProgramState::Clear => AgentState::Done,
    }
}

fn is_program_task_active(state: ProgramState) -> bool {
    matches!(state, ProgramState::Working | ProgramState::Blocked)
}

fn program_task_priority(task: &ProgramTask) -> u8 {
    match task.state {
        ProgramState::Blocked => 5,
        ProgramState::Error => 4,
        ProgramState::Working => 3,
        ProgramState::Done if task.unread_done => 2,
        ProgramState::Done | ProgramState::Idle => 1,
        ProgramState::Clear => 0,
    }
}

fn aggregate_program_table(tasks: &HashMap<String, ProgramTask>) -> Option<(String, Option<u8>)> {
    let (winner_key, winner) = tasks
        .iter()
        .max_by_key(|(_, t)| (program_task_priority(t), t.updated_at, t.seq))?;
    let progress = winner.progress.or_else(|| {
        tasks
            .values()
            .filter(|t| t.state == ProgramState::Working && t.progress.is_some())
            .max_by_key(|t| (t.updated_at, t.seq))
            .and_then(|t| t.progress)
    });
    Some((winner_key.clone(), progress))
}

fn aggregated_program_progress(tasks: &HashMap<String, ProgramTask>) -> Option<u8> {
    aggregate_program_table(tasks).and_then(|(_, progress)| progress)
}

fn evict_one_program_task(tasks: &mut HashMap<String, ProgramTask>) {
    if let Some(victim) = tasks
        .iter()
        .min_by_key(|(_, t)| (is_program_task_active(t.state), t.updated_at, t.seq))
        .map(|(k, _)| k.clone())
    {
        tasks.remove(&victim);
    }
}

fn build_projected_session(
    session_id: u64,
    winner: &ProgramTask,
    progress: Option<u8>,
    revision: u64,
) -> AgentSession {
    AgentSession {
        agent_id: normalize_program_app(winner.app.as_deref()),
        agent_session_id: osc7501_agent_session_id(session_id),
        session: Some(session_id),
        state: map_program_state(winner.state),
        detail: format_program_detail(winner),
        cwd: None,
        title: None,
        transcript: None,
        supports_transcript: false,
        pending: None,
        updated_at: winner.updated_at,
        acked_at: winner.acked_at,
        unread_done: winner.state == ProgramState::Done && winner.unread_done,
        progress,
        process: None,
        revision,
    }
}

fn withdrawal_session(prev: &AgentSession) -> AgentSession {
    let mut gone = prev.clone();
    gone.state = AgentState::Done;
    gone.pending = None;
    gone.detail = None;
    gone.unread_done = false;
    gone.progress = None;
    gone
}

fn withdrawal_msg(prev: &AgentSession) -> ServerMsg {
    withdrawal_session(prev).to_msg()
}

fn projected_wire_eq(a: &AgentSession, b: &AgentSession) -> bool {
    a.agent_id == b.agent_id
        && a.agent_session_id == b.agent_session_id
        && a.session == b.session
        && a.state == b.state
        && a.pending == b.pending
        && a.detail == b.detail
        && a.unread_done == b.unread_done
        && a.progress == b.progress
}

fn emit_projected_diff(
    last_projected: &mut Option<AgentSession>,
    next: AgentSession,
    events: &mut Vec<ServerMsg>,
) {
    match last_projected {
        Some(prev) => {
            if prev.agent_id != next.agent_id {
                events.push(withdrawal_msg(prev));
                events.push(next.to_msg());
            } else if !projected_wire_eq(prev, &next) {
                events.push(next.to_msg());
            }
        }
        None => {
            events.push(next.to_msg());
        }
    }
    *last_projected = Some(next);
}

fn active_hook_key_in(
    sessions: &HashMap<(String, String), AgentSession>,
    session_id: u64,
) -> Option<(String, String)> {
    sessions
        .iter()
        .filter(|(_, s)| s.session == Some(session_id) && s.state != AgentState::Done)
        .max_by_key(|(_, s)| s.revision)
        .map(|(k, _)| k.clone())
}

fn effective_hook_progress(state: AgentState, program_progress: Option<u8>) -> Option<u8> {
    if matches!(state, AgentState::Idle | AgentState::Done) {
        None
    } else {
        program_progress
    }
}

fn sync_active_hook_progress(
    hook: &mut AgentSession,
    program_progress: Option<u8>,
    bump_updated_at: Option<u64>,
    events: &mut Vec<ServerMsg>,
) {
    let target = effective_hook_progress(hook.state, program_progress);
    if hook.progress != target {
        hook.progress = target;
        if let Some(ts) = bump_updated_at
            && target.is_some()
        {
            hook.updated_at = ts;
        }
        events.push(hook.to_msg());
    }
}

#[derive(Debug, Clone)]
struct AutoTitleRecord {
    agent_id: String,
    agent_session_id: String,
    rank: super::title::TitleRank,
    full_title: String,
}

#[derive(Default)]
pub struct AgentSessionStore {
    pub(crate) history: Mutex<super::history::Catalog>,
    pub(crate) history_open: tokio::sync::Mutex<()>,
    sessions: Mutex<HashMap<(String, String), AgentSession>>,
    /// Per-terminal OSC 7501 program status table, physically isolated from Hook sessions.
    /// Lock ordering invariant: ALWAYS acquire `self.sessions` BEFORE `self.program_status`.
    program_status: Mutex<HashMap<u64, SessionProgramTable>>,
    /// Codex 的共享后台进程可能在 CLI 退出后补发工具事件。保留少量结束记录,
    /// 直到新的 SessionStart/UserPromptSubmit,避免旧事件把已关闭的聊天入口重新打开。
    retired_processes: Mutex<VecDeque<AgentSession>>,
    pending: Mutex<HashMap<String, PendingEntry>>,
    answered: Mutex<VecDeque<String>>,
    sweeper_started: AtomicBool,
    program_bridge_started: AtomicBool,
    revision_seq: AtomicU64,
    auto_titles: Mutex<HashMap<u64, AutoTitleRecord>>,
    consumed_osc_seq: Mutex<HashMap<u64, u64>>,
    title_watchers: Mutex<HashSet<u64>>,
}

/// 对一个 agent 会话的清理判决。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sweep {
    /// 从表里删掉
    Drop,
    /// 状态显示成 idle。用于「卡在 working 上很久了」—— 它多半已经不在跑了,
    /// 但还不到该删的程度。
    MarkIdle,
}

/// 清理判决。**纯函数**:`now` 与「托管会话是否还活着」都由调用方给,
/// 这里不读时钟、不查进程,于是可以逐条断言而不引入时间相关的 flaky。
///
/// 规则的顺序是有讲究的:
///
/// 1. **托管会话没了 ⇒ 立即删**。pty 子进程退出意味着里面的 agent 必死,这是比任何
///    超时都硬的证据,所以排在一切时间判断之前。
/// 2. **托管会话还在 ⇒ 不按时间删**。agent 停在那里等你输入时本来就一个事件都不发,
///    「很久没动静」不等于「退出了」—— 按时间删的结果是聊天视图在用户眼前凭空消失
///    (实际发生过:Codex 闲置 10 分钟后被扫掉)。真正退出的由两条更硬的证据收走:
///    终端关了(第 1 条),或同一终端里同一家 agent 开了新会话(见 `apply_superseding`)。
///    `session_stale_secs` 因此只管**没有关联终端**的会话。
/// 3. **正在等人的一律不扫**。人可能在睡觉。挂起请求自己有超时(`pending_timeout_secs`),
///    到点了会把 `pending` 摘掉,那时这条会话才重新进入清理的视野。
/// 4. 空闲删除基准取 `max(updated_at, acked_at)` —— 用户刚看过一眼的会话不该因为
///    「很久没有新事件」被扫掉；但 `Working`/`Thinking`/`Waiting` 的活跃降级只看
///    `updated_at`,避免终端附着或键盘输入刷新 `acked_at` 导致卡死状态永不降级。
///
/// 注意 `MarkIdle` **不刷新时间戳**。参考实现在这里踩过坑:刷新之后「超时转 idle」
/// 会不断把删除的时刻往后推,结果那条会话永远删不掉。这里让 `MarkIdle` 只改显示,
/// 不续命。
pub fn decide(
    now: u64,
    s: &AgentSession,
    host_alive: bool,
    session_stale_secs: u64,
    working_stale_secs: u64,
) -> Option<Sweep> {
    if !host_alive {
        return Some(Sweep::Drop);
    }
    if s.pending.is_some() {
        return None;
    }
    // agent 自己报了结束(SessionEnd)。客户端收到事件时已经移除了,表里留着只会越积越多 ——
    // 终端还在时不按时间删,这类会话就只剩这一条出路
    if s.state == AgentState::Done {
        return Some(Sweep::Drop);
    }
    let idle_age = now.saturating_sub(s.updated_at.max(s.acked_at));
    if s.session.is_none() && idle_age > session_stale_secs {
        return Some(Sweep::Drop);
    }
    let work_age = now.saturating_sub(s.updated_at);
    if work_age > working_stale_secs
        && matches!(
            s.state,
            AgentState::Working | AgentState::Thinking | AgentState::Waiting
        )
    {
        return Some(Sweep::MarkIdle);
    }
    None
}

impl AgentSessionStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// 应用一次更新,返回更新后的快照。会话不存在就地创建。不顶替任何会话。
    pub fn apply(
        &self,
        agent_id: &str,
        agent_session_id: &str,
        session: Option<u64>,
        up: Update,
    ) -> AgentSession {
        self.apply_hook_inner(agent_id, agent_session_id, session, up, false, false)
            .0
    }

    /// 同 [`Self::apply`],另外返回被顶替掉的旧会话(状态已标成 `Done`,调用方负责广播)。
    ///
    /// **顶替**:一个终端的前台同一时刻只跑得了一个同家 agent。同一终端里出现了同一家
    /// agent 的**新**会话(用户退出旧实例又开了一个,或执行 `/clear`),旧的那个
    /// 必然已经结束 —— 这是按时间清理之外收走已退出会话的主要途径。不同家的 agent
    /// 互不顶替:先跑 A 后跑 B 时两边的记录都还有用。
    ///
    /// **只该用在「用户直接驱动」的事件上**(会话开始、用户提交提示词),见
    /// `routes::supersedes`。子代理会用自己的会话 id 发工具事件,拿任意事件来顶替,
    /// 子代理一动就会把主会话挤掉。
    pub fn apply_superseding(
        &self,
        agent_id: &str,
        agent_session_id: &str,
        session: Option<u64>,
        up: Update,
    ) -> (AgentSession, Vec<AgentSession>) {
        let (snap, superseded, _) =
            self.apply_hook_inner(agent_id, agent_session_id, session, up, true, false);
        (snap, superseded)
    }

    /// 应用一次 Hook 更新并返回完整事件序列(含被接管撤回的合成 7501 条目、被顶替的旧 Hook
    /// 会话、本次 Hook 快照事件,以及 Hook 退出时可能触发的外层活跃 7501 回退事件)。
    pub fn apply_hook(
        &self,
        agent_id: &str,
        agent_session_id: &str,
        session: Option<u64>,
        up: Update,
        supersede: bool,
        mark_unread_done: bool,
    ) -> HookApplyOutcome {
        let (snapshot, _, events) = self.apply_hook_inner(
            agent_id,
            agent_session_id,
            session,
            up,
            supersede,
            mark_unread_done,
        );
        HookApplyOutcome { snapshot, events }
    }

    fn apply_hook_inner(
        &self,
        agent_id: &str,
        agent_session_id: &str,
        session: Option<u64>,
        up: Update,
        supersede: bool,
        mark_unread_done: bool,
    ) -> (AgentSession, Vec<AgentSession>, Vec<ServerMsg>) {
        let supports = crate::agent::find(agent_id).is_some_and(|a| a.supports_transcript());
        let key = (agent_id.to_string(), agent_session_id.to_string());
        let mut guard = self.sessions.lock().unwrap();
        {
            let mut retired = self.retired_processes.lock().unwrap();
            let matches = |s: &AgentSession| {
                s.agent_id == agent_id
                    && s.agent_session_id == agent_session_id
                    && s.session == session
            };
            if supersede {
                retired.retain(|s| !matches(s));
            } else if let Some(gone) = retired.iter().find(|s| matches(s)) {
                let snap = gone.clone();
                return (snap.clone(), Vec::new(), vec![snap.to_msg()]);
            }
        }
        let mut superseded = Vec::new();
        if supersede && let Some(host) = session {
            let mut retired = self.retired_processes.lock().unwrap();
            guard.retain(|k, s| {
                let replaced = *k != key
                    && s.agent_id == agent_id
                    && s.session == Some(host)
                    && s.pending.is_none();
                if replaced {
                    let mut gone = s.clone();
                    gone.state = AgentState::Done;
                    gone.unread_done = false;
                    gone.progress = None;
                    retired.push_back(gone.clone());
                    while retired.len() > RETIRED_PROCESS_MEMORY {
                        retired.pop_front();
                    }
                    superseded.push(gone);
                }
                !replaced
            });
        }
        let ts = now();
        let entry = guard.entry(key).or_insert_with(|| AgentSession {
            agent_id: agent_id.to_string(),
            agent_session_id: agent_session_id.to_string(),
            session,
            state: AgentState::Idle,
            detail: None,
            cwd: None,
            title: None,
            transcript: None,
            supports_transcript: false,
            pending: None,
            updated_at: ts,
            acked_at: 0,
            unread_done: false,
            progress: None,
            process: None,
            revision: 0,
        });
        if let Some(s) = up.state {
            entry.state = s;
        }
        // 只覆盖有值的字段:一个只带 tool_name 的事件不该把 cwd 抹掉
        if up.detail.is_some() {
            entry.detail = up.detail;
        }
        if up.cwd.is_some() {
            entry.cwd = up.cwd;
        }
        if up.title.is_some() {
            entry.title = up.title;
        }
        if up.transcript.is_some() {
            entry.transcript = up.transcript;
        }
        entry.supports_transcript = supports;
        if session.is_some() && entry.session != session {
            entry.process = None;
        }
        if session.is_some() {
            entry.session = session;
        }
        if entry.state == AgentState::Done {
            entry.unread_done = false;
            entry.progress = None;
        } else if mark_unread_done {
            entry.unread_done = true;
        } else if matches!(
            up.state,
            Some(
                AgentState::Thinking
                    | AgentState::Working
                    | AgentState::Waiting
                    | AgentState::Error
            )
        ) {
            entry.unread_done = false;
        }
        entry.updated_at = ts;
        entry.revision = self.revision_seq.fetch_add(1, Ordering::SeqCst) + 1;

        // Lock ordering: self.sessions is already held, acquire self.program_status second.
        let mut program_map = self.program_status.lock().unwrap();
        let mut events = Vec::new();
        let host_session = entry.session;
        let final_state = entry.state;

        if final_state != AgentState::Done {
            if let Some(sid) = host_session {
                let mut remove_empty_table = false;
                if let Some(table) = program_map.get_mut(&sid) {
                    if let Some(prev_proj) = table.last_projected.take() {
                        events.push(withdrawal_msg(&prev_proj));
                    }
                    table.last_aggregated_done = false;
                    table
                        .tasks
                        .retain(|_, task| !task.expires_at.is_some_and(|exp| ts >= exp));
                    for task in table.tasks.values_mut() {
                        task.unread_done = false;
                    }
                    if table.tasks.is_empty() {
                        remove_empty_table = true;
                    }
                }
                if remove_empty_table {
                    program_map.remove(&sid);
                }
            }
            let program_progress = host_session
                .and_then(|sid| program_map.get(&sid))
                .and_then(|table| aggregated_program_progress(&table.tasks));
            entry.progress = effective_hook_progress(entry.state, program_progress);
            let snapshot = entry.clone();
            for gone in &superseded {
                events.push(gone.to_msg());
            }
            events.push(snapshot.to_msg());
            (snapshot, superseded, events)
        } else {
            let snapshot = entry.clone();
            for gone in &superseded {
                events.push(gone.to_msg());
            }
            events.push(snapshot.to_msg());
            if let Some(sid) = host_session {
                self.on_hook_exited_locked(
                    sid,
                    &snapshot.agent_id,
                    &guard,
                    &mut program_map,
                    ts,
                    &mut events,
                );
            }
            (snapshot, superseded, events)
        }
    }

    /// 共享的 Hook 退出清理与外层活跃 7501 回退逻辑。
    /// 调用方必须已按锁序持有 `self.sessions` 与 `self.program_status`。
    fn on_hook_exited_locked(
        &self,
        session_id: u64,
        exiting_agent_id: &str,
        sessions: &HashMap<(String, String), AgentSession>,
        program_map: &mut HashMap<u64, SessionProgramTable>,
        ts: u64,
        events: &mut Vec<ServerMsg>,
    ) {
        if active_hook_key_in(sessions, session_id).is_some() {
            return;
        }
        let Some(table) = program_map.get_mut(&session_id) else {
            return;
        };

        table.tasks.retain(|_, task| {
            if task.expires_at.is_some_and(|exp| ts >= exp) {
                return false;
            }
            match task.app.as_deref() {
                None => false,
                Some(app) => normalize_program_app(Some(app)) != exiting_agent_id,
            }
        });

        if table.tasks.is_empty() {
            if let Some(prev) = table.last_projected.take() {
                events.push(withdrawal_msg(&prev));
            }
            table.last_aggregated_done = false;
            program_map.remove(&session_id);
            return;
        }

        let Some((winner_key, progress)) = aggregate_program_table(&table.tasks) else {
            if let Some(prev) = table.last_projected.take() {
                events.push(withdrawal_msg(&prev));
            }
            table.last_aggregated_done = false;
            program_map.remove(&session_id);
            return;
        };
        let winner = &table.tasks[&winner_key];
        if matches!(
            winner.state,
            ProgramState::Working | ProgramState::Blocked | ProgramState::Error
        ) {
            table.last_aggregated_done = false;
            let rev = self.revision_seq.fetch_add(1, Ordering::SeqCst) + 1;
            let projected = build_projected_session(session_id, winner, progress, rev);
            emit_projected_diff(&mut table.last_projected, projected, events);
        } else {
            // Remaining Idle/Done tasks must never resurrect as ghosts after Hook exit.
            if let Some(prev) = table.last_projected.take() {
                events.push(withdrawal_msg(&prev));
            }
            table.last_aggregated_done = false;
            program_map.remove(&session_id);
        }
    }

    /// 接入一条 OSC 7501 程序状态报告,按 Hooks Win 与多子任务优先级仲裁并产出对外事件。
    pub fn apply_program_status(
        &self,
        session_id: u64,
        report: Osc7501Report,
        attached: bool,
    ) -> ProgramStatusOutcome {
        let mut sessions = self.sessions.lock().unwrap();
        let mut program_map = self.program_status.lock().unwrap();
        let active_hook_key = active_hook_key_in(&sessions, session_id);
        let hook_active = active_hook_key.is_some();
        let ts = now();
        let mut outcome = ProgramStatusOutcome::default();

        if report.state == ProgramState::Clear {
            let mut remove_table = false;
            if let Some(table) = program_map.get_mut(&session_id) {
                table
                    .tasks
                    .retain(|_, task| !task.expires_at.is_some_and(|exp| ts >= exp));
                if report.id.is_empty() {
                    table.tasks.clear();
                } else {
                    table.tasks.remove(&report.id);
                }

                if table.tasks.is_empty() {
                    if let Some(hk) = active_hook_key {
                        table.last_projected = None;
                        table.last_aggregated_done = false;
                        if let Some(hook) = sessions.get_mut(&hk) {
                            sync_active_hook_progress(hook, None, None, &mut outcome.events);
                        }
                    } else {
                        if let Some(prev) = table.last_projected.take() {
                            outcome.events.push(withdrawal_msg(&prev));
                        }
                        table.last_aggregated_done = false;
                    }
                    remove_table = true;
                } else if let Some(hk) = active_hook_key {
                    let next_progress = aggregated_program_progress(&table.tasks);
                    if let Some(hook) = sessions.get_mut(&hk) {
                        sync_active_hook_progress(hook, next_progress, None, &mut outcome.events);
                    }
                } else if let Some((winner_key, progress)) = aggregate_program_table(&table.tasks) {
                    let winner = &table.tasks[&winner_key];
                    table.last_aggregated_done = winner.state == ProgramState::Done;
                    let rev = self.revision_seq.fetch_add(1, Ordering::SeqCst) + 1;
                    let projected = build_projected_session(session_id, winner, progress, rev);
                    emit_projected_diff(&mut table.last_projected, projected, &mut outcome.events);
                }
            }
            if remove_table {
                program_map.remove(&session_id);
            }
            return outcome;
        }

        let table = program_map.entry(session_id).or_default();
        table
            .tasks
            .retain(|_, task| !task.expires_at.is_some_and(|exp| ts >= exp));

        if !table.tasks.contains_key(&report.id) {
            while table.tasks.len() >= MAX_PROGRAM_TASKS_PER_SESSION {
                evict_one_program_task(&mut table.tasks);
            }
        }

        let prev = table.tasks.get(&report.id);
        let next_is_active = is_program_task_active(report.state);
        let incoming_app = report
            .app
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let app = if let Some(new_app) = incoming_app {
            Some(new_app)
        } else if let Some(prev) = prev {
            if is_program_task_active(prev.state) {
                prev.app.clone()
            } else if next_is_active {
                None
            } else {
                prev.app.clone()
            }
        } else {
            None
        };

        let progress = match report.state {
            ProgramState::Idle | ProgramState::Done | ProgramState::Clear => None,
            ProgramState::Working | ProgramState::Blocked | ProgramState::Error => report.progress,
        };
        let expires_at = report.ttl_secs.map(|t| ts.saturating_add(t));
        let unread_done = if hook_active {
            false
        } else if report.state == ProgramState::Done {
            prev.filter(|p| p.state == ProgramState::Done)
                .is_some_and(|p| p.unread_done)
        } else {
            false
        };
        let seq = self.revision_seq.fetch_add(1, Ordering::SeqCst) + 1;

        table.tasks.insert(
            report.id,
            ProgramTask {
                state: report.state,
                app,
                kind: report.kind,
                msg: report.msg,
                progress,
                unread_done,
                updated_at: ts,
                acked_at: 0,
                expires_at,
                seq,
            },
        );

        if let Some(hk) = active_hook_key {
            let next_progress = aggregated_program_progress(&table.tasks);
            if let Some(hook) = sessions.get_mut(&hk) {
                sync_active_hook_progress(hook, next_progress, Some(ts), &mut outcome.events);
            }
            return outcome;
        }

        let Some((winner_key, agg_progress)) = aggregate_program_table(&table.tasks) else {
            return outcome;
        };
        let winner_state = table.tasks[&winner_key].state;
        match winner_state {
            ProgramState::Done => {
                if !table.last_aggregated_done {
                    table.last_aggregated_done = true;
                    if let Some(w) = table.tasks.get_mut(&winner_key) {
                        w.unread_done = !attached;
                    }
                    let agent_id = normalize_program_app(table.tasks[&winner_key].app.as_deref());
                    outcome.turn_completed =
                        Some((session_id, agent_id, osc7501_agent_session_id(session_id)));
                }
            }
            ProgramState::Working | ProgramState::Blocked | ProgramState::Error => {
                table.last_aggregated_done = false;
                for task in table.tasks.values_mut() {
                    task.unread_done = false;
                }
            }
            ProgramState::Idle | ProgramState::Clear => {
                table.last_aggregated_done = false;
            }
        }

        let winner = &table.tasks[&winner_key];
        let rev = self.revision_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let projected = build_projected_session(session_id, winner, agg_progress, rev);
        emit_projected_diff(&mut table.last_projected, projected, &mut outcome.events);
        outcome
    }

    /// 托管终端退出或被杀时立即清除其 OSC 7501 状态并撤回已投影条目。
    pub fn clear_program_status_for_session(&self, session_id: u64) -> Vec<ServerMsg> {
        let mut sessions = self.sessions.lock().unwrap();
        let mut program_map = self.program_status.lock().unwrap();
        let Some(mut table) = program_map.remove(&session_id) else {
            return Vec::new();
        };
        let mut events = Vec::new();
        if let Some(prev) = table.last_projected.take() {
            events.push(withdrawal_msg(&prev));
        } else if let Some(hk) = active_hook_key_in(&sessions, session_id)
            && let Some(hook) = sessions.get_mut(&hk)
        {
            sync_active_hook_progress(hook, None, None, &mut events);
        }
        events
    }

    pub fn active_agent_for_session(&self, session_id: u64) -> Option<(String, String)> {
        self.active_agent_snapshot_for_session(session_id)
            .map(|s| (s.agent_id, s.agent_session_id))
    }

    pub fn active_agent_snapshot_for_session(&self, session_id: u64) -> Option<AgentSession> {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.session == Some(session_id) && s.state != AgentState::Done)
            .max_by_key(|s| s.revision)
            .cloned()
    }

    pub fn apply_auto_title(
        &self,
        manager: &crate::session::manager::SessionManager,
        session_id: u64,
        agent_id: &str,
        agent_session_id: &str,
        raw: &str,
        rank: super::title::TitleRank,
    ) -> bool {
        let Some(adapter) = super::find(agent_id) else {
            return false;
        };
        let Some(full_title) = super::title::clean_title(raw, rank, adapter) else {
            return false;
        };
        let concise = super::title::truncate_session_name(
            &full_title,
            super::title::SESSION_NAME_MAX_COLS,
        );

        let mut titles = self.auto_titles.lock().unwrap();
        {
            let mut sessions = self.sessions.lock().unwrap();
            let key = (agent_id.to_string(), agent_session_id.to_string());
            let Some(caller_rev) = sessions
                .get(&key)
                .filter(|a| a.session == Some(session_id) && a.state != AgentState::Done)
                .map(|a| a.revision)
            else {
                return false;
            };

            if let Some(record) = titles.get(&session_id) {
                if record.agent_id == agent_id && record.agent_session_id == agent_session_id {
                    if rank < record.rank {
                        return false;
                    }
                    if rank == super::title::TitleRank::FirstPrompt
                        && record.rank >= super::title::TitleRank::FirstPrompt
                    {
                        return false;
                    }
                    if rank == record.rank && record.full_title == full_title {
                        return false;
                    }
                } else {
                    let prev_key = (record.agent_id.clone(), record.agent_session_id.clone());
                    if let Some(prev_owner) = sessions.get(&prev_key)
                        && prev_owner.session == Some(session_id)
                        && prev_owner.state != AgentState::Done
                        && caller_rev < prev_owner.revision
                    {
                        return false;
                    }
                }
            }

            if let Some(agent) = sessions.get_mut(&key) {
                agent.title = Some(full_title.clone());
            }
        }

        titles.insert(
            session_id,
            AutoTitleRecord {
                agent_id: agent_id.to_string(),
                agent_session_id: agent_session_id.to_string(),
                rank,
                full_title,
            },
        );
        let _ = manager.auto_rename(session_id, &concise);
        true
    }

    pub fn seed_auto_title(
        &self,
        session_id: u64,
        agent_id: &str,
        agent_session_id: &str,
        full_title: String,
        rank: super::title::TitleRank,
    ) {
        if full_title.is_empty() {
            return;
        }
        self.auto_titles.lock().unwrap().insert(
            session_id,
            AutoTitleRecord {
                agent_id: agent_id.to_string(),
                agent_session_id: agent_session_id.to_string(),
                rank,
                full_title,
            },
        );
    }

    pub fn has_explicit_summary(
        &self,
        session_id: u64,
        agent_id: &str,
        agent_session_id: &str,
    ) -> bool {
        self.auto_titles.lock().unwrap().get(&session_id).is_some_and(|r| {
            r.agent_id == agent_id
                && r.agent_session_id == agent_session_id
                && r.rank == super::title::TitleRank::ExplicitSummary
        })
    }

    pub fn record_osc_seq(&self, session_id: u64, seq: u64) -> bool {
        if seq == 0 {
            return false;
        }
        let mut guard = self.consumed_osc_seq.lock().unwrap();
        match guard.get_mut(&session_id) {
            Some(prev) if seq <= *prev => false,
            Some(prev) => {
                *prev = seq;
                true
            }
            None => {
                guard.insert(session_id, seq);
                true
            }
        }
    }

    pub fn claim_title_watcher(&self, session_id: u64) -> bool {
        self.title_watchers.lock().unwrap().insert(session_id)
    }

    pub fn release_title_watcher(&self, session_id: u64) {
        self.title_watchers.lock().unwrap().remove(&session_id);
        self.auto_titles.lock().unwrap().remove(&session_id);
        self.consumed_osc_seq.lock().unwrap().remove(&session_id);
    }

    pub(crate) fn is_retired(&self, agent_id: &str, agent_session_id: &str) -> bool {
        self.retired_processes
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.agent_id == agent_id && s.agent_session_id == agent_session_id)
    }

    /// 记下推导出来的记录路径,免得每次拉消息都重新去文件系统里找一遍。
    pub fn set_transcript(&self, agent_id: &str, agent_session_id: &str, path: String) {
        if let Some(s) = self
            .sessions
            .lock()
            .unwrap()
            .get_mut(&(agent_id.to_string(), agent_session_id.to_string()))
        {
            s.transcript = Some(path);
        }
    }

    pub fn snapshot(&self, agent_id: &str, agent_session_id: &str) -> Option<AgentSession> {
        self.sessions
            .lock()
            .unwrap()
            .get(&(agent_id.to_string(), agent_session_id.to_string()))
            .cloned()
    }

    pub(crate) fn bind_process(&self, s: &AgentSession, process: super::process::Identity) -> bool {
        let mut guard = self.sessions.lock().unwrap();
        let Some(current) = guard.get_mut(&(s.agent_id.clone(), s.agent_session_id.clone())) else {
            return false;
        };
        if current.session != s.session || current.state == AgentState::Done
            || current.process == Some(process)
        {
            return false;
        }
        current.process = Some(process);
        true
    }

    /// 只移除仍绑定这个进程的会话,旧进程的监视器不能删掉后来 resume 的新实例。
    #[cfg(test)]
    pub(crate) fn finish_process(
        &self,
        s: &AgentSession,
        process: super::process::Identity,
    ) -> Option<AgentSession> {
        self.finish_process_with_events(s, process)
            .map(|(gone, _)| gone)
    }

    /// 结束仍绑定该进程的 Hook 会话,同时清理同源/匿名 7501 任务并返回可选的外层活跃 7501 回退事件。
    pub(crate) fn finish_process_with_events(
        &self,
        s: &AgentSession,
        process: super::process::Identity,
    ) -> Option<(AgentSession, Vec<ServerMsg>)> {
        let mut guard = self.sessions.lock().unwrap();
        let key = (s.agent_id.clone(), s.agent_session_id.clone());
        let current = guard.get(&key)?;
        if current.session != s.session || current.process != Some(process) {
            return None;
        }
        let mut gone = guard.remove(&key)?;
        let pending = gone.pending.take();
        gone.state = AgentState::Done;
        gone.unread_done = false;
        gone.progress = None;
        {
            let mut retired = self.retired_processes.lock().unwrap();
            retired.push_back(gone.clone());
            while retired.len() > RETIRED_PROCESS_MEMORY {
                retired.pop_front();
            }
        }
        let mut fallback_events = Vec::new();
        if let Some(sid) = gone.session {
            let mut program_map = self.program_status.lock().unwrap();
            self.on_hook_exited_locked(
                sid,
                &gone.agent_id,
                &guard,
                &mut program_map,
                now(),
                &mut fallback_events,
            );
        }
        drop(guard);
        if let Some(id) = pending {
            self.answer(&id, Decision::NoDecision);
        }
        Some((gone, fallback_events))
    }

    pub fn list(&self) -> Vec<AgentSession> {
        let mut v: Vec<_> = self.sessions.lock().unwrap().values().cloned().collect();
        v.sort_by(|a, b| {
            a.agent_id.cmp(&b.agent_id).then(a.agent_session_id.cmp(&b.agent_session_id))
        });
        v
    }

    /// 对外可见会话列表:所有 Hook 会话 + 所有无活跃 Hook 终端的 OSC 7501 投影会话。
    pub fn list_visible(&self) -> Vec<AgentSession> {
        let sessions = self.sessions.lock().unwrap();
        let program_map = self.program_status.lock().unwrap();
        let mut v: Vec<_> = sessions.values().cloned().collect();
        for (&session_id, table) in program_map.iter() {
            if active_hook_key_in(&sessions, session_id).is_none()
                && let Some(projected) = &table.last_projected
            {
                v.push(projected.clone());
            }
        }
        v.sort_by(|a, b| {
            a.agent_id
                .cmp(&b.agent_id)
                .then(a.agent_session_id.cmp(&b.agent_session_id))
        });
        v
    }

    /// 登记一个挂起请求,返回等待答复的接收端。
    ///
    /// 同时把对应会话置为 `Waiting` 并挂上 `pending` —— 客户端的「有事找你」就是
    /// 靠这两个字段。
    pub fn insert_pending(
        &self,
        meta: PendingRequest,
    ) -> tokio::sync::oneshot::Receiver<Decision> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let key = (meta.agent_id.clone(), meta.agent_session_id.clone());
        if let Some(s) = self.sessions.lock().unwrap().get_mut(&key) {
            s.state = AgentState::Waiting;
            s.pending = Some(meta.id.clone());
            s.unread_done = false;
            s.updated_at = now();
        }
        self.pending
            .lock()
            .unwrap()
            .insert(meta.id.clone(), PendingEntry { meta, tx: Some(tx), answered: false });
        rx
    }

    /// 摘掉一个挂起请求。**由 handler 的 Drop guard 调用** —— agent 侧断开连接时
    /// axum 会把 handler future 丢掉,只有 Drop 能保证条目不会一直挂到超时。
    pub fn remove_pending(&self, id: &str) -> Option<PendingRequest> {
        let entry = self.pending.lock().unwrap().remove(id)?;
        let key = (entry.meta.agent_id.clone(), entry.meta.agent_session_id.clone());
        if let Some(s) = self.sessions.lock().unwrap().get_mut(&key)
            && s.pending.as_deref() == Some(id)
        {
            s.pending = None;
            // 不再等人了,但也说不上在干什么 —— 交给下一个 hook 事件去纠正
            s.state = AgentState::Working;
            s.unread_done = false;
            s.updated_at = now();
        }
        Some(entry.meta)
    }

    pub fn answer(&self, id: &str, decision: Decision) -> AnswerResult {
        let mut guard = self.pending.lock().unwrap();
        let Some(entry) = guard.get_mut(id) else {
            // 条目不在了:可能是刚答完被摘掉,也可能是压根没有过
            return if self.answered.lock().unwrap().iter().any(|x| x == id) {
                AnswerResult::AlreadyAnswered
            } else {
                AnswerResult::NotFound
            };
        };
        if entry.answered {
            return AnswerResult::AlreadyAnswered;
        }
        entry.answered = true;
        let tx = entry.tx.take();
        drop(guard);
        self.remember_answered(id);
        match tx {
            // 接收端已经没了(agent 断开),答复无处可去 —— 但仍算「答过了」
            Some(tx) => {
                let _ = tx.send(decision);
                AnswerResult::Ok
            }
            None => AnswerResult::AlreadyAnswered,
        }
    }

    fn remember_answered(&self, id: &str) {
        let mut a = self.answered.lock().unwrap();
        a.push_back(id.to_string());
        while a.len() > ANSWERED_MEMORY {
            a.pop_front();
        }
    }

    pub fn list_pending(&self) -> Vec<PendingRequest> {
        let mut v: Vec<_> =
            self.pending.lock().unwrap().values().map(|e| e.meta.clone()).collect();
        v.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        v
    }

    /// 跑一轮清理(仅 Hook 会话),返回需要广播出去的变化。
    ///
    /// `host_alive` 由调用方提供(问 `SessionManager` 那个托管会话还在不在)——
    /// 保持这个模块不依赖 session 层。
    pub fn sweep(
        &self,
        now: u64,
        host_alive: &dyn Fn(u64) -> bool,
        session_stale_secs: u64,
        working_stale_secs: u64,
    ) -> Vec<AgentSession> {
        let mut guard = self.sessions.lock().unwrap();
        let (changed, _) =
            sweep_hooks_locked(&mut guard, now, host_alive, session_stale_secs, working_stale_secs);
        changed
    }

    /// 跑一轮双表清理(Hook 会话 + OSC 7501 程序状态),返回所有需要广播的 `ServerMsg`。
    pub fn sweep_msgs(
        &self,
        now: u64,
        host_alive: &dyn Fn(u64) -> bool,
        session_stale_secs: u64,
        working_stale_secs: u64,
    ) -> Vec<ServerMsg> {
        let mut sessions = self.sessions.lock().unwrap();
        let mut program_map = self.program_status.lock().unwrap();
        let (hook_changed, exited_active_hooks) = sweep_hooks_locked(
            &mut sessions,
            now,
            host_alive,
            session_stale_secs,
            working_stale_secs,
        );
        let mut events: Vec<ServerMsg> = hook_changed.into_iter().map(|s| s.to_msg()).collect();

        for (sid, exiting_agent_id) in exited_active_hooks {
            self.on_hook_exited_locked(
                sid,
                &exiting_agent_id,
                &sessions,
                &mut program_map,
                now,
                &mut events,
            );
        }

        let mut program_sids: Vec<u64> = program_map.keys().copied().collect();
        program_sids.sort_unstable();
        for sid in program_sids {
            if !host_alive(sid) {
                if let Some(mut table) = program_map.remove(&sid)
                    && let Some(prev) = table.last_projected.take()
                {
                    events.push(withdrawal_msg(&prev));
                }
                continue;
            }

            let mut changed = false;
            let mut remove_table = false;
            {
                let Some(table) = program_map.get_mut(&sid) else {
                    continue;
                };
                table.tasks.retain(|_, task| {
                    if task.expires_at.is_some_and(|exp| now >= exp) {
                        changed = true;
                        return false;
                    }
                    if task.expires_at.is_none() {
                        let work_age = now.saturating_sub(task.updated_at);
                        let idle_age = now.saturating_sub(task.updated_at.max(task.acked_at));
                        if matches!(task.state, ProgramState::Working | ProgramState::Blocked)
                            && work_age > working_stale_secs
                        {
                            task.state = ProgramState::Idle;
                            task.msg = None;
                            task.kind = None;
                            task.progress = None;
                            changed = true;
                            return true;
                        } else if matches!(
                            task.state,
                            ProgramState::Idle | ProgramState::Done | ProgramState::Error
                        ) && idle_age > session_stale_secs
                        {
                            changed = true;
                            return false;
                        }
                    }
                    true
                });

                if changed {
                    let active_hook_key = active_hook_key_in(&sessions, sid);
                    if table.tasks.is_empty() {
                        if let Some(hk) = active_hook_key {
                            table.last_projected = None;
                            table.last_aggregated_done = false;
                            if let Some(hook) = sessions.get_mut(&hk) {
                                sync_active_hook_progress(hook, None, None, &mut events);
                            }
                        } else {
                            if let Some(prev) = table.last_projected.take() {
                                events.push(withdrawal_msg(&prev));
                            }
                            table.last_aggregated_done = false;
                        }
                        remove_table = true;
                    } else if let Some(hk) = active_hook_key {
                        let next_progress = aggregated_program_progress(&table.tasks);
                        if let Some(hook) = sessions.get_mut(&hk) {
                            sync_active_hook_progress(hook, next_progress, None, &mut events);
                        }
                    } else if let Some((winner_key, progress)) =
                        aggregate_program_table(&table.tasks)
                    {
                        let winner = &table.tasks[&winner_key];
                        if winner.state != ProgramState::Done {
                            table.last_aggregated_done = false;
                        }
                        let rev = self.revision_seq.fetch_add(1, Ordering::SeqCst) + 1;
                        let projected = build_projected_session(sid, winner, progress, rev);
                        emit_projected_diff(&mut table.last_projected, projected, &mut events);
                    }
                }
            }
            if remove_table {
                program_map.remove(&sid);
            }
        }
        events
    }

    /// 起一个后台清理任务。**只会真正启动一次** —— desktop 重建 HTTP 层时
    /// `serve()` 会再调一次,不能因此多出一个扫描器。
    pub fn start_sweeper(
        self: &Arc<Self>,
        manager: Arc<crate::session::manager::SessionManager>,
        session_stale_secs: u64,
        working_stale_secs: u64,
    ) {
        if self.sweeper_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let store = Arc::downgrade(self);
        tokio::spawn(async move {
            // interval 的第一跳是**立即**触发的,而这个任务的首次轮询会被推迟到
            // 运行时下一次调度 —— 于是「立即」有可能落在启动之后的任意一点,把刚
            // 建好的会话当场扫掉。用 interval_at 把第一跳推到一个周期之后,启动
            // 瞬间不做任何判断。
            let period = std::time::Duration::from_secs(10);
            let mut tick =
                tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            loop {
                tick.tick().await;
                // store 没人要了就退出,不留悬空任务
                let Some(store) = store.upgrade() else { break };
                let alive = |id: u64| manager.get(id).is_some();
                for msg in store.sweep_msgs(now(), &alive, session_stale_secs, working_stale_secs) {
                    manager.publish(msg);
                }
            }
        });
    }

    /// 启动 PTY OSC 7501 程序状态桥接任务。**只会真正启动一次** —— desktop 重建 HTTP 层时
    /// `serve()` 会再调一次,不能因此多出一个桥接任务。
    pub fn start_program_status_bridge(
        self: &Arc<Self>,
        manager: Arc<crate::session::manager::SessionManager>,
    ) {
        if self.program_bridge_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let store = Arc::downgrade(self);
        let mut rx = manager.program_status_events();
        let manager = Arc::downgrade(&manager);
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(crate::session::manager::SessionProgramEvent::Report {
                        session_id,
                        report,
                    }) => {
                        let (Some(store), Some(manager)) = (store.upgrade(), manager.upgrade())
                        else {
                            break;
                        };
                        let Some(session) = manager.get(session_id) else {
                            continue;
                        };
                        if session.has_exited() {
                            continue;
                        }
                        let attached = session.attached_clients() > 0;
                        let outcome = store.apply_program_status(session_id, report, attached);
                        for msg in outcome.events {
                            manager.publish(msg);
                        }
                        if let Some((sid, agent_id, agent_session_id)) = outcome.turn_completed {
                            manager.turn_completed(sid, &agent_id, &agent_session_id);
                        }
                    }
                    Ok(crate::session::manager::SessionProgramEvent::SessionClosed {
                        session_id,
                    }) => {
                        let (Some(store), Some(manager)) = (store.upgrade(), manager.upgrade())
                        else {
                            break;
                        };
                        for msg in store.clear_program_status_for_session(session_id) {
                            manager.publish(msg);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::debug!(skipped, "program status bridge lagged");
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    fn ack_program_table_locked(
        &self,
        session_id: u64,
        ts: u64,
        sessions: &HashMap<(String, String), AgentSession>,
        program_map: &mut HashMap<u64, SessionProgramTable>,
    ) -> Vec<AgentSession> {
        let Some(table) = program_map.get_mut(&session_id) else {
            return Vec::new();
        };
        let mut cleared_any = false;
        for task in table.tasks.values_mut() {
            task.acked_at = ts;
            if task.unread_done {
                task.unread_done = false;
                cleared_any = true;
            }
        }
        if !cleared_any {
            if let Some(prev) = table.last_projected.as_mut() {
                prev.acked_at = ts;
            }
            return Vec::new();
        }
        if active_hook_key_in(sessions, session_id).is_some() || table.last_projected.is_none() {
            return Vec::new();
        }
        let Some((winner_key, progress)) = aggregate_program_table(&table.tasks) else {
            return Vec::new();
        };
        let winner = &table.tasks[&winner_key];
        if winner.state != ProgramState::Done {
            table.last_aggregated_done = false;
        }
        let rev = self.revision_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let projected = build_projected_session(session_id, winner, progress, rev);
        let mut changed = Vec::new();
        if let Some(prev) = table.last_projected.as_ref() {
            if prev.agent_id != projected.agent_id {
                changed.push(withdrawal_session(prev));
                changed.push(projected.clone());
            } else if !projected_wire_eq(prev, &projected) {
                changed.push(projected.clone());
            }
        }
        table.last_projected = Some(projected);
        changed
    }

    /// 任意客户端附着到终端时自动清零未读完成态并推进 `acked_at`,仅对实际由 `true` 变为 `false`
    /// 的可见会话产出广播事件。
    pub fn on_session_attached(&self, session_id: u64) -> Vec<ServerMsg> {
        let mut sessions = self.sessions.lock().unwrap();
        let mut program_map = self.program_status.lock().unwrap();
        let ts = now();
        let mut hook_changed = Vec::new();
        for s in sessions.values_mut() {
            if s.session == Some(session_id) {
                s.acked_at = ts;
                if s.unread_done && s.state != AgentState::Done {
                    s.unread_done = false;
                    hook_changed.push(s.clone());
                }
            }
        }
        hook_changed.sort_by(|a, b| {
            a.agent_id
                .cmp(&b.agent_id)
                .then(a.agent_session_id.cmp(&b.agent_session_id))
        });
        let mut events: Vec<ServerMsg> = hook_changed.into_iter().map(|s| s.to_msg()).collect();
        for updated in
            self.ack_program_table_locked(session_id, ts, &sessions, &mut program_map)
        {
            events.push(updated.to_msg());
        }
        events
    }

    /// 收到终端输入时清零未读完成态并推进 `acked_at`;保留既有 Hook Enter/Ctrl-C 解除幽灵
    /// `Waiting` 的逻辑,但不对 OSC 7501 `Blocked` 做输入猜测翻转。
    pub fn on_terminal_input(&self, session_id: u64, data: &[u8]) -> Vec<AgentSession> {
        if data.is_empty() {
            return Vec::new();
        }
        let is_interrupt = data.contains(&0x03)
            || std::str::from_utf8(data)
                .is_ok_and(|s| s.contains("\x1b[67;46;3;1;"));
        let is_submit = data.contains(&b'\r')
            || data.contains(&b'\n')
            || std::str::from_utf8(data)
                .is_ok_and(|s| s.contains("\x1b[13;28;13;1;"));
        let mut changed = Vec::new();
        let mut sessions = self.sessions.lock().unwrap();
        let mut program_map = self.program_status.lock().unwrap();
        let ts = now();
        for s in sessions.values_mut() {
            if s.session != Some(session_id) {
                continue;
            }
            s.acked_at = ts;
            let mut session_changed = false;
            if s.unread_done && s.state != AgentState::Done {
                s.unread_done = false;
                session_changed = true;
            }
            if (is_interrupt || is_submit)
                && s.state == AgentState::Waiting
                && s.pending.is_none()
            {
                if is_interrupt {
                    s.state = AgentState::Idle;
                    s.progress = None;
                } else {
                    s.state = AgentState::Working;
                }
                s.detail = None;
                s.updated_at = ts;
                session_changed = true;
            }
            if session_changed {
                changed.push(s.clone());
            }
        }
        changed.extend(
            self.ack_program_table_locked(session_id, ts, &sessions, &mut program_map),
        );
        changed
    }

    pub fn drop_by_session(&self, session: u64) -> Vec<AgentSession> {
        let mut guard = self.sessions.lock().unwrap();
        let dead: Vec<_> = guard
            .values()
            .filter(|s| s.session == Some(session))
            .map(|s| {
                let mut s = s.clone();
                s.state = AgentState::Done;
                s.pending = None;
                s.unread_done = false;
                s.progress = None;
                s
            })
            .collect();
        guard.retain(|_, s| s.session != Some(session));
        dead
    }
}

fn sweep_hooks_locked(
    sessions: &mut HashMap<(String, String), AgentSession>,
    now: u64,
    host_alive: &dyn Fn(u64) -> bool,
    session_stale_secs: u64,
    working_stale_secs: u64,
) -> (Vec<AgentSession>, Vec<(u64, String)>) {
    let mut changed = Vec::new();
    let mut exited_active_hooks = Vec::new();
    sessions.retain(|_, s| {
        let alive = s.session.map(host_alive).unwrap_or(true);
        match decide(now, s, alive, session_stale_secs, working_stale_secs) {
            Some(Sweep::Drop) => {
                let was_active = s.state != AgentState::Done;
                let mut gone = s.clone();
                gone.state = AgentState::Done;
                gone.pending = None;
                gone.unread_done = false;
                gone.progress = None;
                changed.push(gone);
                if alive
                    && was_active
                    && let Some(sid) = s.session
                {
                    exited_active_hooks.push((sid, s.agent_id.clone()));
                }
                false
            }
            Some(Sweep::MarkIdle) => {
                s.state = AgentState::Idle;
                s.detail = None;
                s.progress = None;
                // 刻意不动 updated_at:见 `decide` 的文档
                changed.push(s.clone());
                true
            }
            None => true,
        }
    });
    (changed, exited_active_hooks)
}


#[cfg(test)]
mod tests {
    use super::{load_or_create_hook_token, read_hook_token};

    #[test]
    fn hook_token_survives_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("hook-token");
        let first = load_or_create_hook_token(&path).unwrap();
        assert_eq!(load_or_create_hook_token(&path).unwrap(), first);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn broken_hook_token_file_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hook-token");
        for bad in ["", "   \n", "short", "has space in it 1234567890"] {
            std::fs::write(&path, bad).unwrap();
            let t = load_or_create_hook_token(&path).unwrap();
            assert!(t.len() >= 16, "{bad:?}");
            assert_eq!(read_hook_token(&path).unwrap().as_deref(), Some(t.as_str()));
        }
    }

    use super::*;

    fn session(state: AgentState, updated_at: u64) -> AgentSession {
        AgentSession {
            agent_id: "claude-code".into(),
            agent_session_id: "s1".into(),
            session: Some(1),
            state,
            detail: None,
            cwd: None,
            title: None,
            transcript: None,
            supports_transcript: false,
            pending: None,
            updated_at,
            acked_at: 0,
            unread_done: false,
            progress: None,
            process: None,
            revision: 0,
        }
    }

    /// 托管会话没了是比任何超时都硬的证据,必须排在时间判断之前 —— 哪怕它刚刚
    /// 才有过活动。
    #[test]
    fn dead_host_beats_every_timeout() {
        let s = session(AgentState::Working, 1000);
        assert_eq!(decide(1000, &s, false, 600, 300), Some(Sweep::Drop));
    }

    #[test]
    fn fresh_session_is_left_alone() {
        let s = session(AgentState::Working, 1000);
        assert_eq!(decide(1010, &s, true, 600, 300), None);
    }

    /// 人可能在睡觉。挂起请求自己有超时,轮不到清理来替它做决定。
    #[test]
    fn waiting_for_a_human_is_never_swept() {
        let mut s = session(AgentState::Waiting, 0);
        s.pending = Some("p1".into());
        assert_eq!(decide(99_999, &s, true, 600, 300), None);
    }

    #[test]
    fn stuck_working_becomes_idle() {
        let s = session(AgentState::Working, 0);
        assert_eq!(decide(301, &s, true, 600, 300), Some(Sweep::MarkIdle));
    }

    /// idle 的会话不该被「卡住」规则碰,它只等 session_stale。
    #[test]
    fn idle_session_is_not_marked_again() {
        let s = session(AgentState::Idle, 0);
        assert_eq!(decide(301, &s, true, 600, 300), None);
    }

    /// agent 报了结束的,下一轮清理就删 —— 终端还在时不按时间删,不然它们会一直留着。
    #[test]
    fn done_session_is_dropped_even_while_host_lives() {
        let s = session(AgentState::Done, 0);
        assert_eq!(decide(1, &s, true, 600, 300), Some(Sweep::Drop));
    }

    /// 没有关联终端的会话才按时间清理。
    #[test]
    fn very_old_unhosted_session_is_dropped() {
        let mut s = session(AgentState::Idle, 0);
        s.session = None;
        assert_eq!(decide(601, &s, true, 600, 300), Some(Sweep::Drop));
    }

    /// 终端还在时,闲置多久都不删 —— agent 等你输入时本来就不发事件(Codex 闲置
    /// 10 分钟后聊天视图凭空消失,就是按时间删出来的)。
    #[test]
    fn hosted_idle_session_survives_any_age() {
        let s = session(AgentState::Idle, 0);
        assert_eq!(decide(1_000_000, &s, true, 600, 300), None);
    }

    /// 用户点过「知道了」之后倒计时应当从那一刻重新开始。
    #[test]
    fn ack_extends_the_clock() {
        let mut s = session(AgentState::Idle, 0);
        s.session = None;
        s.acked_at = 600;
        assert_eq!(decide(900, &s, true, 600, 300), None);
        assert_eq!(decide(1201, &s, true, 600, 300), Some(Sweep::Drop));
    }

    /// `MarkIdle` 不刷新时间戳 —— 否则「超时转 idle」会把删除时刻不断往后推,
    /// 那条会话永远删不掉(参考实现踩过的坑)。
    #[test]
    fn mark_idle_does_not_extend_life() {
        let store = AgentSessionStore::new();
        store.apply(
            "claude-code",
            "s1",
            None,
            Update { state: Some(AgentState::Working), ..Default::default() },
        );
        let before = store.list()[0].updated_at;
        let changed = store.sweep(before + 301, &|_| true, 600, 300);
        assert_eq!(changed.len(), 1);
        assert_eq!(store.list()[0].state, AgentState::Idle);
        assert_eq!(store.list()[0].updated_at, before, "MarkIdle 不该续命");
        // 再走到 session_stale,必须能被删掉
        let changed = store.sweep(before + 601, &|_| true, 600, 300);
        assert_eq!(changed.len(), 1);
        assert!(store.list().is_empty(), "转成 idle 之后仍然必须能被删掉");
    }

    #[test]
    fn sweep_drops_sessions_whose_host_is_gone() {
        let store = AgentSessionStore::new();
        store.apply("claude-code", "s1", Some(7), Update::default());
        let changed = store.sweep(now(), &|_| false, 600, 300);
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].state, AgentState::Done);
        assert!(store.list().is_empty());
    }

    /// 同一终端里同一家 agent 开了新会话 ⇒ 旧的必然结束了,标成 Done 交给调用方广播。
    #[test]
    fn new_session_of_same_agent_in_same_terminal_supersedes_old() {
        let store = AgentSessionStore::new();
        store.apply("codex", "old", Some(2), Update::default());
        store.apply("codex", "elsewhere", Some(3), Update::default());
        let (_, gone) = store.apply_superseding("codex", "new", Some(2), Update::default());
        assert_eq!(gone.len(), 1);
        assert_eq!((gone[0].agent_session_id.as_str(), gone[0].state), ("old", AgentState::Done));
        let mut left: Vec<_> = store.list().into_iter().map(|s| s.agent_session_id).collect();
        left.sort();
        assert_eq!(left, ["elsewhere", "new"]);
        // 已有会话的后续事件不再顶替任何人
        let (_, gone) = store.apply_superseding("codex", "new", Some(2), Update::default());
        assert!(gone.is_empty());
    }

    /// 普通事件(子代理的工具调用就是这种)不顶替:否则子代理一动,主会话就被挤掉。
    #[test]
    fn plain_apply_never_supersedes() {
        let store = AgentSessionStore::new();
        store.apply("grok", "main", Some(2), Update::default());
        store.apply("grok", "subagent", Some(2), Update::default());
        assert_eq!(store.list().len(), 2);
    }

    /// 不同家的 agent 互不顶替:先 codex 后 claude 时两边的记录都还有用。
    /// 等人回答的也不顶替 —— 那个请求还挂着,得等它自己收场。
    #[test]
    fn other_agents_and_pending_requests_are_not_superseded() {
        let store = AgentSessionStore::new();
        store.apply("codex", "c", Some(2), Update::default());
        store.apply("claude-code", "w", Some(2), Update::default());
        let _rx = store.insert_pending(PendingRequest {
            id: "p1".into(),
            agent_id: "claude-code".into(),
            agent_session_id: "w".into(),
            session: Some(2),
            tool_name: None,
            tool_input: serde_json::Value::Null,
            created_at: 0,
            expires_at: 0,
        });
        let (_, gone) = store.apply_superseding("claude-code", "x", Some(2), Update::default());
        assert!(gone.is_empty());
        assert_eq!(store.list().len(), 3);
    }

    #[test]
    fn stuck_waiting_without_pending_becomes_idle_on_sweep_or_terminal_input() {
        let s = session(AgentState::Waiting, 0);
        assert_eq!(decide(301, &s, true, 600, 300), Some(Sweep::MarkIdle));

        let store = AgentSessionStore::new();
        store.apply(
            "claude-code",
            "s-wait",
            Some(9),
            Update {
                state: Some(AgentState::Waiting),
                detail: Some("idle_prompt".into()),
                ..Default::default()
            },
        );
        // Typing ordinary characters does not clear Waiting until Enter or Ctrl+C
        assert!(store.on_terminal_input(9, b"hello").is_empty());
        let changed = store.on_terminal_input(9, b"\r");
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].state, AgentState::Working);
        assert_eq!(changed[0].detail, None);
    }

    #[test]
    fn lower_revision_adapter_cannot_override_newer_active_owner_title() {
        use crate::agent::title::TitleRank;

        let mgr = crate::session::manager::SessionManager::new(
            1 << 20,
            crate::config::WindowSize::default(),
        );
        let session = crate::session::pty::test_support::session();
        let sid = session.id;
        mgr.insert_test_session(session);

        let store = AgentSessionStore::new();
        // Agent A starts first (lower revision), then Agent B starts on the same PTY (higher revision).
        let snap_a = store.apply(
            "claude-code",
            "a1",
            Some(sid),
            Update { state: Some(AgentState::Working), ..Default::default() },
        );
        let snap_b = store.apply(
            "codex",
            "b1",
            Some(sid),
            Update { state: Some(AgentState::Idle), ..Default::default() },
        );
        assert!(snap_a.revision < snap_b.revision);

        // Newer Agent B claims session title ownership.
        assert!(store.apply_auto_title(
            &mgr,
            sid,
            "codex",
            "b1",
            "Codex Active Task",
            TitleRank::OscTitle,
        ));
        assert_eq!(mgr.get(sid).unwrap().info().name, "Codex Active Task");

        // Older Agent A finishing a late ExplicitSummary must NOT overwrite B or SessionInfo.name.
        assert!(!store.apply_auto_title(
            &mgr,
            sid,
            "claude-code",
            "a1",
            "Stale Claude Summary",
            TitleRank::ExplicitSummary,
        ));
        assert_eq!(mgr.get(sid).unwrap().info().name, "Codex Active Task");
        {
            let titles = store.auto_titles.lock().unwrap();
            let rec = titles.get(&sid).expect("auto_titles record should remain");
            assert_eq!(rec.agent_id, "codex");
            assert_eq!(rec.agent_session_id, "b1");
            assert_eq!(rec.rank, TitleRank::OscTitle);
            assert_eq!(rec.full_title, "Codex Active Task");
        }
        assert_eq!(store.snapshot("claude-code", "a1").unwrap().title, None);
        assert_eq!(
            store.snapshot("codex", "b1").unwrap().title.as_deref(),
            Some("Codex Active Task")
        );

        // Once Agent B finishes (Done), still-active Agent A can take ownership again.
        store.apply(
            "codex",
            "b1",
            Some(sid),
            Update { state: Some(AgentState::Done), ..Default::default() },
        );
        assert!(store.apply_auto_title(
            &mgr,
            sid,
            "claude-code",
            "a1",
            "Resumed Claude Summary",
            TitleRank::ExplicitSummary,
        ));
        assert_eq!(mgr.get(sid).unwrap().info().name, "Resumed Claude Summary");
        assert_eq!(
            store.auto_titles.lock().unwrap().get(&sid).unwrap().agent_id,
            "claude-code"
        );
    }

    fn osc_report(state: crate::session::osc52::ProgramState) -> crate::session::osc52::Osc7501Report {
        crate::session::osc52::Osc7501Report {
            state,
            kind: None,
            progress: None,
            app: None,
            id: String::new(),
            ttl_secs: None,
            msg: None,
        }
    }

    #[test]
    fn multi_terminal_same_app_uses_distinct_session_ids() {
        use crate::session::osc52::ProgramState;

        let store = AgentSessionStore::new();
        let mut r1 = osc_report(ProgramState::Working);
        r1.app = Some("cargo".into());
        let out1 = store.apply_program_status(1, r1.clone(), false);
        assert!(out1.turn_completed.is_none());
        assert_eq!(out1.events.len(), 1);
        assert!(matches!(
            &out1.events[0],
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(1),
                state: AgentState::Working,
                unread_done: false,
                progress: None,
                ..
            } if agent_id == "cargo" && agent_session_id == "osc7501-1"
        ));

        let out2 = store.apply_program_status(2, r1, false);
        assert_eq!(out2.events.len(), 1);
        assert!(matches!(
            &out2.events[0],
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(2),
                state: AgentState::Working,
                ..
            } if agent_id == "cargo" && agent_session_id == "osc7501-2"
        ));

        let visible = store.list_visible();
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0].agent_session_id, osc7501_agent_session_id(1));
        assert_eq!(visible[1].agent_session_id, osc7501_agent_session_id(2));
        assert!(!visible[0].supports_transcript);
        assert!(visible[0].pending.is_none());

        // Hook-only internal APIs must never observe synthetic osc7501-* entries.
        assert!(store.list().is_empty());
        assert!(store.active_agent_for_session(1).is_none());
        assert!(store.active_agent_snapshot_for_session(1).is_none());
        assert!(store.active_agent_snapshot_for_session(2).is_none());

        // Clearing terminal 1 withdraws only osc7501-1, leaving terminal 2 intact.
        let cleared1 = store.apply_program_status(1, osc_report(ProgramState::Clear), false);
        assert_eq!(cleared1.events.len(), 1);
        assert!(matches!(
            &cleared1.events[0],
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(1),
                state: AgentState::Done,
                ..
            } if agent_id == "cargo" && agent_session_id == "osc7501-1"
        ));
        let remaining = store.list_visible();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].agent_session_id, "osc7501-2");

        // Closing terminal 2 withdraws osc7501-2 immediately; repeated close is a no-op.
        let closed2 = store.clear_program_status_for_session(2);
        assert_eq!(closed2.len(), 1);
        assert!(matches!(
            &closed2[0],
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(2),
                state: AgentState::Done,
                ..
            } if agent_id == "cargo" && agent_session_id == "osc7501-2"
        ));
        assert!(store.list_visible().is_empty());
        assert!(store.clear_program_status_for_session(2).is_empty());
    }

    #[test]
    fn osc7501_same_id_field_inheritance_and_reset() {
        use crate::session::osc52::ProgramState;

        let store = AgentSessionStore::new();

        // Brand normalization coverage + Blocked kind mapping.
        for (raw, expected) in [
            (Some("claude"), "claude-code"),
            (Some("Claude-Code"), "claude-code"),
            (Some("codex"), "codex"),
            (Some("codex-cli"), "codex"),
            (Some("opencode"), "opencode"),
            (Some("copilot"), "copilot"),
            (Some("github-copilot"), "copilot"),
            (Some("pi"), "pi"),
            (Some("grok"), "grok"),
            (Some("agy"), "antigravity"),
            (Some("antigravity"), "antigravity"),
            (Some("Terraform"), "terraform"),
            (Some(""), "program"),
            (None, "program"),
        ] {
            assert_eq!(normalize_program_app(raw), expected, "raw={raw:?}");
        }

        // 1) Initial active working report with all fields set.
        let mut r1 = osc_report(ProgramState::Working);
        r1.app = Some("cargo".into());
        r1.msg = Some("a".into());
        r1.progress = Some(20);
        r1.ttl_secs = Some(30);
        let out1 = store.apply_program_status(1, r1, false);
        assert_eq!(out1.events.len(), 1);
        assert!(matches!(
            &out1.events[0],
            ServerMsg::AgentEvent {
                agent_id,
                state: AgentState::Working,
                detail,
                progress: Some(20),
                ..
            } if agent_id == "cargo" && detail.as_deref() == Some("a")
        ));

        // 2) Active -> active omitting app/msg/ttl inherits app="cargo", clears msg & ttl, updates progress.
        let mut r2 = osc_report(ProgramState::Working);
        r2.progress = Some(60);
        let out2 = store.apply_program_status(1, r2, false);
        assert_eq!(out2.events.len(), 1);
        assert!(matches!(
            &out2.events[0],
            ServerMsg::AgentEvent {
                agent_id,
                state: AgentState::Working,
                detail: None,
                progress: Some(60),
                ..
            } if agent_id == "cargo"
        ));
        let before = store.list_visible()[0].updated_at;
        assert!(
            store.sweep_msgs(before + 35, &|_| true, 600, 300).is_empty(),
            "omitted ttl must reset previous expires_at instead of carrying it over"
        );

        // 3) Active -> resting Done omitting app inherits app="cargo", clears progress, marks unread_done.
        let mut r3 = osc_report(ProgramState::Done);
        r3.progress = Some(99);
        let out3 = store.apply_program_status(1, r3, false);
        assert_eq!(
            out3.turn_completed,
            Some((1, "cargo".into(), "osc7501-1".into()))
        );
        assert_eq!(out3.events.len(), 1);
        assert!(matches!(
            &out3.events[0],
            ServerMsg::AgentEvent {
                agent_id,
                state: AgentState::Idle,
                unread_done: true,
                progress: None,
                ..
            } if agent_id == "cargo"
        ));

        // 4) Resting Done -> resting Idle omitting app keeps app="cargo".
        let out4 = store.apply_program_status(1, osc_report(ProgramState::Idle), false);
        assert!(out4.turn_completed.is_none());
        assert_eq!(out4.events.len(), 1);
        assert!(matches!(
            &out4.events[0],
            ServerMsg::AgentEvent {
                agent_id,
                state: AgentState::Idle,
                unread_done: false,
                progress: None,
                ..
            } if agent_id == "cargo"
        ));

        // 5) Resting -> active Working omitting app resets app to "program", emitting cargo Done + program Working.
        let out5 = store.apply_program_status(1, osc_report(ProgramState::Working), false);
        assert_eq!(out5.events.len(), 2);
        assert!(matches!(
            &out5.events[0],
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                state: AgentState::Done,
                ..
            } if agent_id == "cargo" && agent_session_id == "osc7501-1"
        ));
        assert!(matches!(
            &out5.events[1],
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                state: AgentState::Working,
                ..
            } if agent_id == "program" && agent_session_id == "osc7501-1"
        ));

        // 6) Verify Blocked kind detail mapping and msg precedence.
        for (kind, msg, expected_detail) in [
            (Some("permission"), None, Some("permission_prompt")),
            (Some("question"), None, Some("agent_needs_input")),
            (Some("auth"), None, Some("auth")),
            (Some("custom_wait"), None, Some("custom_wait")),
            (Some("permission"), Some("Apply 3"), Some("Apply 3")),
        ] {
            let mut r = osc_report(ProgramState::Blocked);
            r.kind = kind.map(str::to_string);
            r.msg = msg.map(str::to_string);
            let out = store.apply_program_status(1, r, false);
            assert_eq!(out.events.len(), 1);
            assert!(matches!(
                &out.events[0],
                ServerMsg::AgentEvent {
                    state: AgentState::Waiting,
                    detail,
                    ..
                } if detail.as_deref() == expected_detail
            ));
        }
    }

    #[test]
    fn osc7501_multitask_priority_and_aggregated_turn_completed() {
        use crate::session::osc52::ProgramState;

        let store = AgentSessionStore::new();

        // main working (progress=35) + sub working (no progress)
        let mut main_w = osc_report(ProgramState::Working);
        main_w.id = "main".into();
        main_w.app = Some("cargo".into());
        main_w.progress = Some(35);
        store.apply_program_status(1, main_w, false);

        let mut sub_w = osc_report(ProgramState::Working);
        sub_w.id = "sub".into();
        sub_w.app = Some("cargo".into());
        let out_sub_w = store.apply_program_status(1, sub_w, false);
        // Winner is sub (newer), progress falls back to active Working main's 35, wire-identical -> no duplicate event.
        assert!(out_sub_w.events.is_empty());
        assert_eq!(store.list_visible()[0].progress, Some(35));

        // sub blocked beats working, keeps main's active progress=35
        let mut sub_b = osc_report(ProgramState::Blocked);
        sub_b.id = "sub".into();
        sub_b.kind = Some("permission".into());
        let out_b = store.apply_program_status(1, sub_b, false);
        assert_eq!(out_b.events.len(), 1);
        assert!(matches!(
            &out_b.events[0],
            ServerMsg::AgentEvent {
                state: AgentState::Waiting,
                detail,
                progress: Some(35),
                ..
            } if detail.as_deref() == Some("permission_prompt")
        ));

        // sub error beats working, keeps main's active progress=35
        let mut sub_e = osc_report(ProgramState::Error);
        sub_e.id = "sub".into();
        sub_e.msg = Some("sub failed".into());
        let out_e = store.apply_program_status(1, sub_e, false);
        assert_eq!(out_e.events.len(), 1);
        assert!(matches!(
            &out_e.events[0],
            ServerMsg::AgentEvent {
                state: AgentState::Error,
                detail,
                progress: Some(35),
                ..
            } if detail.as_deref() == Some("sub failed")
        ));

        // sub done while main is still working: stays Working, NO turn_completed, NO unread_done
        let mut sub_d = osc_report(ProgramState::Done);
        sub_d.id = "sub".into();
        let out_sub_d = store.apply_program_status(1, sub_d, false);
        assert!(out_sub_d.turn_completed.is_none());
        assert_eq!(out_sub_d.events.len(), 1);
        assert!(matches!(
            &out_sub_d.events[0],
            ServerMsg::AgentEvent {
                state: AgentState::Working,
                unread_done: false,
                progress: Some(35),
                ..
            }
        ));

        // main done: aggregated winner becomes Done -> fires turn_completed once + unread_done=true
        let mut main_d = osc_report(ProgramState::Done);
        main_d.id = "main".into();
        let out_main_d = store.apply_program_status(1, main_d.clone(), false);
        assert_eq!(
            out_main_d.turn_completed,
            Some((1, "cargo".into(), "osc7501-1".into()))
        );
        assert_eq!(out_main_d.events.len(), 1);
        assert!(matches!(
            &out_main_d.events[0],
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                state: AgentState::Idle,
                unread_done: true,
                progress: None,
                ..
            } if agent_id == "cargo" && agent_session_id == "osc7501-1"
        ));

        // Duplicate done does not fire turn_completed again or emit noisy duplicate event.
        let dup = store.apply_program_status(1, main_d.clone(), false);
        assert!(dup.turn_completed.is_none());
        assert!(dup.events.is_empty());

        // Done -> Blocked -> Done re-arms aggregated turn_completed.
        let mut main_b = osc_report(ProgramState::Blocked);
        main_b.id = "main".into();
        main_b.app = Some("cargo".into());
        store.apply_program_status(1, main_b, false);
        let second_d = store.apply_program_status(1, main_d, false);
        assert_eq!(
            second_d.turn_completed,
            Some((1, "cargo".into(), "osc7501-1".into()))
        );

        // Clearing only "sub" keeps "main" visible; clearing "main" withdraws osc7501-1.
        let mut clr_sub = osc_report(ProgramState::Clear);
        clr_sub.id = "sub".into();
        assert!(store.apply_program_status(1, clr_sub, false).events.is_empty());
        assert_eq!(store.list_visible().len(), 1);

        let mut clr_main = osc_report(ProgramState::Clear);
        clr_main.id = "main".into();
        let clr_out = store.apply_program_status(1, clr_main, false);
        assert_eq!(clr_out.events.len(), 1);
        assert!(matches!(
            &clr_out.events[0],
            ServerMsg::AgentEvent {
                state: AgentState::Done,
                agent_session_id,
                ..
            } if agent_session_id == "osc7501-1"
        ));
        assert!(store.list_visible().is_empty());
    }

    #[test]
    fn hooks_win_takeover_progress_enrichment_and_no_ghost_resurrection() {
        use crate::agent::process::Identity;
        use crate::session::osc52::ProgramState;

        let store = AgentSessionStore::new();

        // 1) Pure 7501 app=claude working emits ("claude-code", "osc7501-1").
        let mut r = osc_report(ProgramState::Working);
        r.app = Some("claude".into());
        let out = store.apply_program_status(1, r, false);
        assert_eq!(out.events.len(), 1);
        assert!(matches!(
            &out.events[0],
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                state: AgentState::Working,
                ..
            } if agent_id == "claude-code" && agent_session_id == "osc7501-1"
        ));

        // 2) Hook SessionStart takes over: withdraws osc7501-1 + emits Hook Idle.
        let takeover = store.apply_hook(
            "claude-code",
            "hk1",
            Some(1),
            Update {
                state: Some(AgentState::Idle),
                ..Default::default()
            },
            true,
            false,
        );
        assert_eq!(takeover.events.len(), 2);
        assert!(matches!(
            &takeover.events[0],
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                state: AgentState::Done,
                ..
            } if agent_id == "claude-code" && agent_session_id == "osc7501-1"
        ));
        assert!(matches!(
            &takeover.events[1],
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                state: AgentState::Idle,
                progress: None,
                ..
            } if agent_id == "claude-code" && agent_session_id == "hk1"
        ));
        assert_eq!(store.list_visible().len(), 1);
        assert_eq!(store.list_visible()[0].agent_session_id, "hk1");

        // 3) While Hook is Idle, incoming 7501 progress and subtask Clear must NOT attach progress to it.
        let mut idle_prog = osc_report(ProgramState::Working);
        idle_prog.app = Some("claude".into());
        idle_prog.progress = Some(40);
        let idle_prog_out = store.apply_program_status(1, idle_prog, false);
        assert!(idle_prog_out.events.is_empty());
        assert!(idle_prog_out.turn_completed.is_none());
        assert_eq!(store.snapshot("claude-code", "hk1").unwrap().progress, None);

        let mut idle_sub = osc_report(ProgramState::Working);
        idle_sub.id = "sub".into();
        idle_sub.app = Some("claude".into());
        idle_sub.progress = Some(45);
        assert!(store.apply_program_status(1, idle_sub, false).events.is_empty());
        let mut idle_clr = osc_report(ProgramState::Clear);
        idle_clr.id = "sub".into();
        assert!(store.apply_program_status(1, idle_clr, false).events.is_empty());
        assert_eq!(store.snapshot("claude-code", "hk1").unwrap().progress, None);

        // Transition Hook to Working: borrows current 7501 progress (40); subsequent 7501 working:progress=55 enriches Hook without spawning synthetic session.
        let hook_work = store.apply_hook(
            "claude-code",
            "hk1",
            Some(1),
            Update {
                state: Some(AgentState::Working),
                ..Default::default()
            },
            false,
            false,
        );
        assert_eq!(hook_work.snapshot.progress, Some(40));

        let mut prog = osc_report(ProgramState::Working);
        prog.app = Some("claude".into());
        prog.progress = Some(55);
        let prog_out = store.apply_program_status(1, prog, false);
        assert!(prog_out.turn_completed.is_none());
        assert_eq!(prog_out.events.len(), 1);
        assert!(matches!(
            &prog_out.events[0],
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                state: AgentState::Working,
                progress: Some(55),
                unread_done: false,
                ..
            } if agent_id == "claude-code" && agent_session_id == "hk1"
        ));
        assert_eq!(store.list_visible().len(), 1);

        // Also record an anonymous 7501 task while Hook is active (no progress change -> 0 events).
        let mut anon = osc_report(ProgramState::Working);
        anon.id = "anon".into();
        let anon_out = store.apply_program_status(1, anon, false);
        assert!(anon_out.events.is_empty());

        // Hook Stop clears progress; subsequent suppressed 7501 done produces zero events, zero turn_completed, unread_done=false.
        let hook_stop = store.apply_hook(
            "claude-code",
            "hk1",
            Some(1),
            Update {
                state: Some(AgentState::Idle),
                ..Default::default()
            },
            false,
            false,
        );
        assert_eq!(hook_stop.snapshot.progress, None);
        let mut d7501 = osc_report(ProgramState::Done);
        d7501.app = Some("claude".into());
        let sup_done = store.apply_program_status(1, d7501, false);
        assert!(sup_done.events.is_empty());
        assert!(sup_done.turn_completed.is_none());
        assert!(!store.snapshot("claude-code", "hk1").unwrap().unread_done);

        // 4) Hook SessionEnd purges matching claude-code and anonymous tasks -> no ghost osc7501-1 resurrects.
        let end = store.apply_hook(
            "claude-code",
            "hk1",
            Some(1),
            Update {
                state: Some(AgentState::Done),
                ..Default::default()
            },
            false,
            false,
        );
        assert_eq!(end.events.len(), 1);
        assert!(matches!(
            &end.events[0],
            ServerMsg::AgentEvent {
                agent_session_id,
                state: AgentState::Done,
                ..
            } if agent_session_id == "hk1"
        ));
        assert!(
            !store
                .list_visible()
                .iter()
                .any(|s| s.agent_session_id == "osc7501-1"),
            "no ghost osc7501-1 may resurrect after SessionEnd"
        );

        // 5) Distinct outer app=make active task falls back on SessionEnd.
        let mut outer = osc_report(ProgramState::Working);
        outer.id = "outer".into();
        outer.app = Some("make".into());
        outer.msg = Some("building".into());
        store.apply_program_status(2, outer, false);

        store.apply_hook(
            "claude-code",
            "hk2",
            Some(2),
            Update {
                state: Some(AgentState::Working),
                ..Default::default()
            },
            true,
            false,
        );
        let mut inner = osc_report(ProgramState::Working);
        inner.id = "inner".into();
        inner.app = Some("claude".into());
        store.apply_program_status(2, inner, false);

        let end2 = store.apply_hook(
            "claude-code",
            "hk2",
            Some(2),
            Update {
                state: Some(AgentState::Done),
                ..Default::default()
            },
            false,
            false,
        );
        assert_eq!(end2.events.len(), 2);
        assert!(matches!(
            &end2.events[0],
            ServerMsg::AgentEvent {
                agent_session_id,
                state: AgentState::Done,
                ..
            } if agent_session_id == "hk2"
        ));
        assert!(matches!(
            &end2.events[1],
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(2),
                state: AgentState::Working,
                detail,
                ..
            } if agent_id == "make"
                && agent_session_id == "osc7501-2"
                && detail.as_deref() == Some("building")
        ));
        assert!(store
            .list_visible()
            .iter()
            .any(|s| s.agent_id == "make" && s.agent_session_id == "osc7501-2"));

        // 6) Distinct outer app=make active task also falls back on finish_process_with_events.
        let mut outer3 = osc_report(ProgramState::Working);
        outer3.id = "outer".into();
        outer3.app = Some("make".into());
        store.apply_program_status(3, outer3, false);

        let hk3 = store.apply_hook(
            "codex",
            "cx3",
            Some(3),
            Update {
                state: Some(AgentState::Working),
                ..Default::default()
            },
            true,
            false,
        );
        let mut inner3 = osc_report(ProgramState::Working);
        inner3.id = "cx".into();
        inner3.app = Some("codex-cli".into());
        store.apply_program_status(3, inner3, false);
        let mut anon3 = osc_report(ProgramState::Working);
        anon3.id = "anon".into();
        store.apply_program_status(3, anon3, false);

        let proc_id = Identity { pid: 42, started_at: 100 };
        assert!(store.bind_process(&hk3.snapshot, proc_id));
        let (gone, fallback_events) = store
            .finish_process_with_events(&hk3.snapshot, proc_id)
            .expect("process exit must finish Hook session");
        assert_eq!(gone.state, AgentState::Done);
        assert_eq!(fallback_events.len(), 1);
        assert!(matches!(
            &fallback_events[0],
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(3),
                state: AgentState::Working,
                ..
            } if agent_id == "make" && agent_session_id == "osc7501-3"
        ));

        // 7) Resting outer Idle/Done task does NOT resurrect after Hook exit.
        let mut resting = osc_report(ProgramState::Done);
        resting.app = Some("make".into());
        store.apply_program_status(4, resting, true);
        store.apply_hook(
            "claude-code",
            "hk4",
            Some(4),
            Update {
                state: Some(AgentState::Working),
                ..Default::default()
            },
            true,
            false,
        );
        let end4 = store.apply_hook(
            "claude-code",
            "hk4",
            Some(4),
            Update {
                state: Some(AgentState::Done),
                ..Default::default()
            },
            false,
            false,
        );
        assert_eq!(end4.events.len(), 1);
        assert!(!store
            .list_visible()
            .iter()
            .any(|s| s.agent_session_id == "osc7501-4"));
    }

    #[test]
    fn hooks_win_multi_hook_exit_preserves_live_7501_and_primary_progress() {
        use crate::session::osc52::ProgramState;

        let store = AgentSessionStore::new();

        // Subagent and primary same-brand Hook are both active on terminal 10 (primary has latest revision).
        store.apply_hook(
            "claude-code",
            "sub-hk",
            Some(10),
            Update {
                state: Some(AgentState::Working),
                ..Default::default()
            },
            false,
            false,
        );
        store.apply_hook(
            "claude-code",
            "main-hk",
            Some(10),
            Update {
                state: Some(AgentState::Working),
                ..Default::default()
            },
            false,
            false,
        );

        let mut prog = osc_report(ProgramState::Working);
        prog.app = Some("claude".into());
        prog.progress = Some(45);
        let prog_out = store.apply_program_status(10, prog, false);
        assert_eq!(prog_out.events.len(), 1);
        assert_eq!(store.snapshot("claude-code", "main-hk").unwrap().progress, Some(45));

        // Subagent exits while primary Hook remains active: must NOT purge live 7501 tasks or strand progress.
        let sub_end = store.apply_hook(
            "claude-code",
            "sub-hk",
            Some(10),
            Update {
                state: Some(AgentState::Done),
                ..Default::default()
            },
            false,
            false,
        );
        assert_eq!(sub_end.events.len(), 1);
        assert!(
            store.program_status.lock().unwrap().contains_key(&10),
            "live 7501 tasks must not be purged while primary Hook is still active"
        );
        assert_eq!(store.snapshot("claude-code", "main-hk").unwrap().progress, Some(45));

        // Primary Hook continues receiving progress updates (and clearing to None when 7501 finishes).
        let mut prog2 = osc_report(ProgramState::Working);
        prog2.app = Some("claude".into());
        prog2.progress = Some(80);
        let prog2_out = store.apply_program_status(10, prog2, false);
        assert_eq!(prog2_out.events.len(), 1);
        assert_eq!(store.snapshot("claude-code", "main-hk").unwrap().progress, Some(80));

        // Once primary Hook also exits, same-brand 7501 task is purged with no ghost resurrection.
        let main_end = store.apply_hook(
            "claude-code",
            "main-hk",
            Some(10),
            Update {
                state: Some(AgentState::Done),
                ..Default::default()
            },
            false,
            false,
        );
        assert_eq!(main_end.events.len(), 1);
        assert!(!store.program_status.lock().unwrap().contains_key(&10));
        assert!(!store
            .list_visible()
            .iter()
            .any(|s| s.agent_session_id == "osc7501-10"));
    }

    #[test]
    fn hooks_win_direct_session_end_withdraws_live_7501_projection() {
        use crate::session::osc52::ProgramState;

        let store = AgentSessionStore::new();

        // Case A: pure 7501 matching-brand projection exists when direct SessionEnd arrives -> table empties and withdraws osc7501-11.
        let mut r11 = osc_report(ProgramState::Working);
        r11.app = Some("claude".into());
        store.apply_program_status(11, r11, false);
        assert!(store
            .list_visible()
            .iter()
            .any(|s| s.agent_session_id == "osc7501-11"));

        let end11 = store.apply_hook(
            "claude-code",
            "hk11",
            Some(11),
            Update {
                state: Some(AgentState::Done),
                ..Default::default()
            },
            false,
            false,
        );
        assert_eq!(end11.events.len(), 2);
        assert!(matches!(
            &end11.events[0],
            ServerMsg::AgentEvent {
                agent_session_id,
                state: AgentState::Done,
                ..
            } if agent_session_id == "hk11"
        ));
        assert!(matches!(
            &end11.events[1],
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(11),
                state: AgentState::Done,
                ..
            } if agent_id == "claude-code" && agent_session_id == "osc7501-11"
        ));
        assert!(!store
            .list_visible()
            .iter()
            .any(|s| s.agent_session_id == "osc7501-11"));

        // Case B: pure 7501 resting (Done) non-matching projection exists when direct SessionEnd arrives -> table drops and withdraws osc7501-12.
        let mut r12 = osc_report(ProgramState::Done);
        r12.app = Some("make".into());
        store.apply_program_status(12, r12, false);
        assert!(store
            .list_visible()
            .iter()
            .any(|s| s.agent_session_id == "osc7501-12"));

        let end12 = store.apply_hook(
            "claude-code",
            "hk12",
            Some(12),
            Update {
                state: Some(AgentState::Done),
                ..Default::default()
            },
            false,
            false,
        );
        assert_eq!(end12.events.len(), 2);
        assert!(matches!(
            &end12.events[0],
            ServerMsg::AgentEvent {
                agent_session_id,
                state: AgentState::Done,
                ..
            } if agent_session_id == "hk12"
        ));
        assert!(matches!(
            &end12.events[1],
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(12),
                state: AgentState::Done,
                ..
            } if agent_id == "make" && agent_session_id == "osc7501-12"
        ));
        assert!(!store
            .list_visible()
            .iter()
            .any(|s| s.agent_session_id == "osc7501-12"));
    }

    #[test]
    fn unread_done_attach_and_input_clear_for_hook_and_7501() {
        use crate::session::osc52::ProgramState;

        let store = AgentSessionStore::new();

        // Hook: unattached Stop sets unread_done=true in a single event; Attach clears once.
        let stop_unattached = store.apply_hook(
            "claude-code",
            "hk1",
            Some(1),
            Update {
                state: Some(AgentState::Idle),
                ..Default::default()
            },
            false,
            true,
        );
        assert_eq!(stop_unattached.events.len(), 1);
        assert!(stop_unattached.snapshot.unread_done);
        assert!(matches!(
            &stop_unattached.events[0],
            ServerMsg::AgentEvent {
                state: AgentState::Idle,
                unread_done: true,
                ..
            }
        ));

        let attached_ev = store.on_session_attached(1);
        assert_eq!(attached_ev.len(), 1);
        assert!(matches!(
            &attached_ev[0],
            ServerMsg::AgentEvent {
                agent_session_id,
                unread_done: false,
                ..
            } if agent_session_id == "hk1"
        ));
        assert!(store.on_session_attached(1).is_empty(), "second attach must be a no-op");

        // Hook: attached Stop sets unread_done=false.
        let stop_attached = store.apply_hook(
            "claude-code",
            "hk1",
            Some(1),
            Update {
                state: Some(AgentState::Idle),
                ..Default::default()
            },
            false,
            false,
        );
        assert!(!stop_attached.snapshot.unread_done);

        // Hook: non-Enter input clears unread_done; empty input does nothing.
        store.apply_hook(
            "claude-code",
            "hk1",
            Some(1),
            Update {
                state: Some(AgentState::Idle),
                ..Default::default()
            },
            false,
            true,
        );
        assert!(store.on_terminal_input(1, b"").is_empty());
        assert!(store.snapshot("claude-code", "hk1").unwrap().unread_done);
        let input_cleared = store.on_terminal_input(1, b"a");
        assert_eq!(input_cleared.len(), 1);
        assert!(!input_cleared[0].unread_done);
        assert!(store.on_terminal_input(1, b"b").is_empty());

        // Hook: entering active Working resets unread_done=false.
        store.apply_hook(
            "claude-code",
            "hk1",
            Some(1),
            Update {
                state: Some(AgentState::Idle),
                ..Default::default()
            },
            false,
            true,
        );
        let back_to_work = store.apply_hook(
            "claude-code",
            "hk1",
            Some(1),
            Update {
                state: Some(AgentState::Working),
                ..Default::default()
            },
            false,
            false,
        );
        assert!(!back_to_work.snapshot.unread_done);

        // 7501: unattached Done sets unread_done=true; Attach clears once, second attach is a no-op.
        let mut d2 = osc_report(ProgramState::Done);
        d2.app = Some("cargo".into());
        let out2 = store.apply_program_status(2, d2, false);
        assert!(matches!(
            &out2.events[0],
            ServerMsg::AgentEvent {
                state: AgentState::Idle,
                unread_done: true,
                ..
            }
        ));
        let att2 = store.on_session_attached(2);
        assert_eq!(att2.len(), 1);
        assert!(matches!(
            &att2[0],
            ServerMsg::AgentEvent {
                agent_session_id,
                unread_done: false,
                ..
            } if agent_session_id == "osc7501-2"
        ));
        assert!(store.on_session_attached(2).is_empty());

        // 7501: attached Done keeps unread_done=false while still firing turn_completed.
        let mut d3 = osc_report(ProgramState::Done);
        d3.app = Some("cargo".into());
        let out3 = store.apply_program_status(3, d3, true);
        assert_eq!(
            out3.turn_completed,
            Some((3, "cargo".into(), "osc7501-3".into()))
        );
        assert!(matches!(
            &out3.events[0],
            ServerMsg::AgentEvent {
                state: AgentState::Idle,
                unread_done: false,
                ..
            }
        ));

        // 7501: non-Enter input clears unread_done on Done task.
        let mut d4 = osc_report(ProgramState::Done);
        d4.app = Some("cargo".into());
        store.apply_program_status(4, d4, false);
        let in4 = store.on_terminal_input(4, b"a");
        assert_eq!(in4.len(), 1);
        assert_eq!(in4[0].agent_session_id, "osc7501-4");
        assert!(!in4[0].unread_done);
        assert!(store.on_terminal_input(4, b"b").is_empty());

        // 7501: Blocked (Waiting) must NOT flip on terminal input (including Enter / Ctrl-C).
        let mut b5 = osc_report(ProgramState::Blocked);
        b5.app = Some("terraform".into());
        b5.kind = Some("permission".into());
        store.apply_program_status(5, b5, false);
        assert!(store.on_terminal_input(5, b"a").is_empty());
        assert!(store.on_terminal_input(5, b"\r").is_empty());
        assert!(store.on_terminal_input(5, b"\x03").is_empty());
        let vis5 = store
            .list_visible()
            .into_iter()
            .find(|s| s.agent_session_id == "osc7501-5")
            .unwrap();
        assert_eq!(vis5.state, AgentState::Waiting);
    }

    #[test]
    fn osc7501_sweeper_handles_ttl_override_error_and_stale() {
        use crate::session::osc52::ProgramState;

        let store = AgentSessionStore::new();

        // 1) Explicit ttl=900 overrides working_stale_secs=300 and session_stale_secs=600, drops at expires_at.
        let mut ttl_task = osc_report(ProgramState::Working);
        ttl_task.app = Some("deploy".into());
        ttl_task.ttl_secs = Some(900);
        store.apply_program_status(1, ttl_task, false);
        let t1 = store
            .list_visible()
            .into_iter()
            .find(|s| s.session == Some(1))
            .unwrap()
            .updated_at;
        assert!(store.sweep_msgs(t1 + 301, &|_| true, 600, 300).is_empty());
        assert!(store.sweep_msgs(t1 + 601, &|_| true, 600, 300).is_empty());
        let exp1 = store.sweep_msgs(t1 + 900, &|_| true, 600, 300);
        assert_eq!(exp1.len(), 1);
        assert!(matches!(
            &exp1[0],
            ServerMsg::AgentEvent {
                agent_session_id,
                state: AgentState::Done,
                ..
            } if agent_session_id == "osc7501-1"
        ));

        // 2) Error without ttl survives working_stale_secs=300, drops at session_stale_secs=600.
        let mut err_task = osc_report(ProgramState::Error);
        err_task.app = Some("make".into());
        store.apply_program_status(2, err_task, false);
        let t2 = store
            .list_visible()
            .into_iter()
            .find(|s| s.session == Some(2))
            .unwrap()
            .updated_at;
        assert!(store.sweep_msgs(t2 + 301, &|_| true, 600, 300).is_empty());
        let exp2 = store.sweep_msgs(t2 + 601, &|_| true, 600, 300);
        assert_eq!(exp2.len(), 1);
        assert!(matches!(
            &exp2[0],
            ServerMsg::AgentEvent {
                agent_session_id,
                state: AgentState::Done,
                ..
            } if agent_session_id == "osc7501-2"
        ));

        // 3) Working & Blocked without ttl downgrade to Idle at working_stale_secs without refreshing updated_at, then drop at session_stale_secs.
        let mut w3 = osc_report(ProgramState::Working);
        w3.app = Some("cargo".into());
        w3.progress = Some(40);
        w3.msg = Some("compiling".into());
        store.apply_program_status(3, w3, false);

        let mut b4 = osc_report(ProgramState::Blocked);
        b4.app = Some("terraform".into());
        b4.kind = Some("permission".into());
        store.apply_program_status(4, b4, false);

        let t3 = store
            .list_visible()
            .into_iter()
            .find(|s| s.session == Some(3))
            .unwrap()
            .updated_at;
        let t4 = store
            .list_visible()
            .into_iter()
            .find(|s| s.session == Some(4))
            .unwrap()
            .updated_at;
        let base = t3.max(t4);

        let idle_ev = store.sweep_msgs(base + 301, &|_| true, 600, 300);
        assert_eq!(idle_ev.len(), 2);
        for ev in &idle_ev {
            assert!(matches!(
                ev,
                ServerMsg::AgentEvent {
                    state: AgentState::Idle,
                    detail: None,
                    progress: None,
                    ..
                }
            ));
        }
        let s3_after = store
            .list_visible()
            .into_iter()
            .find(|s| s.session == Some(3))
            .unwrap();
        assert_eq!(s3_after.updated_at, t3, "downgrade to Idle must not refresh updated_at");

        let drop_ev = store.sweep_msgs(base + 601, &|_| true, 600, 300);
        assert_eq!(drop_ev.len(), 2);
        assert!(drop_ev.iter().all(|e| matches!(
            e,
            ServerMsg::AgentEvent {
                state: AgentState::Done,
                ..
            }
        )));
        assert!(store.list_visible().is_empty());

        // 4) Dead host immediately withdraws 7501 projection.
        let mut d5 = osc_report(ProgramState::Working);
        d5.app = Some("cargo".into());
        store.apply_program_status(5, d5, false);
        let dead5 = store.sweep_msgs(now(), &|id| id != 5, 600, 300);
        assert_eq!(dead5.len(), 1);
        assert!(matches!(
            &dead5[0],
            ServerMsg::AgentEvent {
                agent_session_id,
                state: AgentState::Done,
                ..
            } if agent_session_id == "osc7501-5"
        ));

        // 5) Active Hook clears stale borrowed progress when 7501 task expires in sweeper.
        store.apply_hook(
            "claude-code",
            "hk6",
            Some(6),
            Update {
                state: Some(AgentState::Working),
                ..Default::default()
            },
            true,
            false,
        );
        let mut p6 = osc_report(ProgramState::Working);
        p6.app = Some("cargo".into());
        p6.progress = Some(75);
        p6.ttl_secs = Some(10);
        store.apply_program_status(6, p6, false);
        assert_eq!(store.snapshot("claude-code", "hk6").unwrap().progress, Some(75));
        let t6 = store.snapshot("claude-code", "hk6").unwrap().updated_at;
        let cleared6 = store.sweep_msgs(t6 + 15, &|_| true, 600, 300);
        assert_eq!(cleared6.len(), 1);
        assert!(matches!(
            &cleared6[0],
            ServerMsg::AgentEvent {
                agent_session_id,
                progress: None,
                ..
            } if agent_session_id == "hk6"
        ));
        assert_eq!(store.snapshot("claude-code", "hk6").unwrap().progress, None);

        // 6) Max 32 task IDs per terminal: evicts oldest inactive (Idle/Done/Error) first, then oldest overall.
        for i in 0..31 {
            let mut r = osc_report(ProgramState::Working);
            r.id = format!("w{i}");
            r.app = Some(format!("app{i}"));
            store.apply_program_status(7, r, false);
        }
        let mut inactive = osc_report(ProgramState::Idle);
        inactive.id = "idle-newest".into();
        inactive.app = Some("idleapp".into());
        store.apply_program_status(7, inactive, false);
        assert_eq!(store.program_status.lock().unwrap()[&7].tasks.len(), 32);

        // 33rd distinct id must evict the inactive task first even though it is newer than w0.
        let mut w31 = osc_report(ProgramState::Working);
        w31.id = "w31".into();
        w31.app = Some("app31".into());
        store.apply_program_status(7, w31, false);
        {
            let map = store.program_status.lock().unwrap();
            let tasks = &map[&7].tasks;
            assert_eq!(tasks.len(), 32);
            assert!(!tasks.contains_key("idle-newest"), "inactive task must be evicted before active tasks");
            assert!(tasks.contains_key("w0"));
            assert!(tasks.contains_key("w31"));
        }

        // 34th distinct id when all 32 are active must evict oldest active task w0.
        let mut w32 = osc_report(ProgramState::Working);
        w32.id = "w32".into();
        w32.app = Some("app32".into());
        store.apply_program_status(7, w32, false);
        {
            let map = store.program_status.lock().unwrap();
            let tasks = &map[&7].tasks;
            assert_eq!(tasks.len(), 32);
            assert!(!tasks.contains_key("w0"), "oldest active task must be evicted when no inactive tasks exist");
            assert!(tasks.contains_key("w1"));
            assert!(tasks.contains_key("w32"));
        }
    }

    #[tokio::test]
    async fn program_status_bridge_ignores_late_report_for_missing_or_exited_session() {
        use crate::session::manager::{AgentNotice, SessionManager, SessionProgramEvent};
        use crate::session::pty::test_support;
        use std::time::Duration;

        let manager = SessionManager::new(1 << 16, Default::default());
        let store = Arc::new(AgentSessionStore::new());
        let mut events = manager.events();
        let mut notices = manager.agent_notices();

        let live_session = test_support::session();
        let live_id = live_session.id;
        manager.insert_test_session(live_session.clone());

        store.start_program_status_bridge(manager.clone());

        // 1) Late Reports for a missing/already-killed session id (999) must be ignored.
        let mut dead_working = osc_report(ProgramState::Working);
        dead_working.app = Some("cargo".into());
        let mut dead_done = osc_report(ProgramState::Done);
        dead_done.app = Some("cargo".into());
        manager.send_test_program_event(SessionProgramEvent::Report {
            session_id: 999,
            report: dead_working,
        });
        manager.send_test_program_event(SessionProgramEvent::Report {
            session_id: 999,
            report: dead_done,
        });

        // Barrier: a valid report for live_id proves the earlier events were processed first.
        let mut live_working = osc_report(ProgramState::Working);
        live_working.app = Some("cargo".into());
        manager.send_test_program_event(SessionProgramEvent::Report {
            session_id: live_id,
            report: live_working,
        });

        let first = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(
                first,
                ServerMsg::AgentEvent {
                    session: Some(sid),
                    state: AgentState::Working,
                    ..
                } if sid == live_id
            ),
            "expected only live session event, got {first:?}"
        );
        assert!(
            !store.program_status.lock().unwrap().contains_key(&999),
            "missing session 999 must not be resurrected in program_status"
        );
        assert!(
            store.list_visible().iter().all(|s| s.session != Some(999)),
            "missing session 999 must not appear in list_visible()"
        );
        while let Ok(notice) = notices.try_recv() {
            assert!(
                !matches!(notice, AgentNotice::TurnCompleted { session: 999, .. }),
                "missing session 999 must not fire TurnCompleted"
            );
        }

        // 2) Exited session still in manager map must also ignore trailing Reports.
        test_support::mark_exited(&live_session);
        manager.send_test_program_event(SessionProgramEvent::SessionClosed {
            session_id: live_id,
        });
        let withdrawn = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            withdrawn,
            ServerMsg::AgentEvent {
                session: Some(sid),
                state: AgentState::Done,
                ..
            } if sid == live_id
        ));

        let mut trailing_done = osc_report(ProgramState::Done);
        trailing_done.app = Some("cargo".into());
        manager.send_test_program_event(SessionProgramEvent::Report {
            session_id: live_id,
            report: trailing_done,
        });

        let unexpected = tokio::time::timeout(Duration::from_millis(150), events.recv()).await;
        assert!(
            unexpected.is_err(),
            "trailing Report on exited session must not emit AgentEvent, got {unexpected:?}"
        );
        assert!(
            !store.program_status.lock().unwrap().contains_key(&live_id),
            "exited session must not be resurrected in program_status"
        );
        assert!(store.list_visible().is_empty());
        while let Ok(notice) = notices.try_recv() {
            assert!(
                !matches!(notice, AgentNotice::TurnCompleted { session, .. } if session == live_id),
                "exited session must not fire TurnCompleted"
            );
        }
    }

    #[tokio::test]
    async fn program_status_bridge_exits_cleanly_when_session_manager_is_dropped() {
        use crate::session::manager::SessionManager;
        use std::time::Duration;

        let manager = SessionManager::new(1 << 16, Default::default());
        let weak_manager = Arc::downgrade(&manager);
        let store = Arc::new(AgentSessionStore::new());

        store.start_program_status_bridge(manager.clone());
        assert_eq!(Arc::weak_count(&store), 1);

        drop(manager);
        assert!(
            weak_manager.upgrade().is_none(),
            "bridge task must not hold a strong Arc<SessionManager>"
        );

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while Arc::weak_count(&store) > 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "bridge task did not exit after SessionManager was dropped (weak_count={})",
                Arc::weak_count(&store)
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[test]
    fn ack_does_not_delay_working_stale_downgrade_for_hook_and_7501() {
        use crate::session::osc52::ProgramState;

        // 1) Pure decide(): acked_at must NOT delay working_stale_secs downgrade for active Hook states.
        for state in [AgentState::Working, AgentState::Thinking, AgentState::Waiting] {
            let mut s = session(state, 0);
            s.acked_at = 250;
            assert_eq!(
                decide(301, &s, true, 600, 300),
                Some(Sweep::MarkIdle),
                "acked_at must not delay MarkIdle for {state:?}"
            );
        }

        let store = AgentSessionStore::new();
        let base = now().saturating_sub(250);

        // Session 1: Hook Working
        store.apply_hook(
            "claude-code",
            "hk-work",
            Some(1),
            Update {
                state: Some(AgentState::Working),
                detail: Some("running tests".into()),
                ..Default::default()
            },
            false,
            false,
        );
        // Session 2: Hook Waiting (no pending)
        store.apply_hook(
            "claude-code",
            "hk-wait",
            Some(2),
            Update {
                state: Some(AgentState::Waiting),
                detail: Some("idle_prompt".into()),
                ..Default::default()
            },
            false,
            false,
        );
        // Session 3: OSC 7501 Working
        let mut r3 = osc_report(ProgramState::Working);
        r3.app = Some("cargo".into());
        r3.msg = Some("compiling".into());
        r3.progress = Some(40);
        store.apply_program_status(3, r3, false);

        // Session 4: OSC 7501 Blocked
        let mut r4 = osc_report(ProgramState::Blocked);
        r4.app = Some("terraform".into());
        r4.kind = Some("permission".into());
        store.apply_program_status(4, r4, false);

        // Session 5: OSC 7501 resting Done (acked_at MUST still extend session_stale_secs drop)
        let mut r5 = osc_report(ProgramState::Done);
        r5.app = Some("make".into());
        store.apply_program_status(5, r5, false);

        // Backdate updated_at by 250s so subsequent input/attach sets acked_at > updated_at.
        {
            let mut sessions = store.sessions.lock().unwrap();
            for s in sessions.values_mut() {
                s.updated_at = base;
            }
            let mut program_map = store.program_status.lock().unwrap();
            for table in program_map.values_mut() {
                for task in table.tasks.values_mut() {
                    task.updated_at = base;
                }
                if let Some(proj) = table.last_projected.as_mut() {
                    proj.updated_at = base;
                }
            }
        }

        // Ordinary input + attach on every session advances acked_at to now() (>= base + 250).
        for sid in 1..=5 {
            store.on_terminal_input(sid, b"x");
            store.on_session_attached(sid);
        }

        let acked5 = store
            .program_status
            .lock()
            .unwrap()
            .get(&5)
            .unwrap()
            .tasks
            .values()
            .next()
            .unwrap()
            .acked_at;
        assert!(acked5 > base, "attach/input must have advanced acked_at past base");

        // At base + 301, all 4 stuck active sessions (Hook Working/Waiting + 7501 Working/Blocked)
        // must downgrade to Idle despite recent acked_at.
        let downgraded = store.sweep_msgs(base + 301, &|_| true, 600, 300);
        assert_eq!(
            downgraded.len(),
            4,
            "all 4 stuck active sessions must downgrade to Idle, got {downgraded:?}"
        );
        for ev in &downgraded {
            assert!(
                matches!(
                    ev,
                    ServerMsg::AgentEvent {
                        state: AgentState::Idle,
                        detail: None,
                        progress: None,
                        ..
                    }
                ),
                "expected Idle with cleared detail/progress, got {ev:?}"
            );
        }

        // Resting 7501 Done session 5 must NOT drop at base + 601 because acked_at extended session_stale_secs,
        // and MUST drop once acked_at + 601 is reached.
        let at_base_601 = store.sweep_msgs(base + 601, &|_| true, 600, 300);
        assert!(
            !at_base_601.iter().any(|ev| matches!(
                ev,
                ServerMsg::AgentEvent {
                    agent_session_id,
                    state: AgentState::Done,
                    ..
                } if agent_session_id == "osc7501-5"
            )),
            "acked_at must still extend session_stale_secs for resting 7501 session 5"
        );
        let at_acked_601 = store.sweep_msgs(acked5 + 601, &|_| true, 600, 300);
        assert!(
            at_acked_601.iter().any(|ev| matches!(
                ev,
                ServerMsg::AgentEvent {
                    agent_session_id,
                    state: AgentState::Done,
                    ..
                } if agent_session_id == "osc7501-5"
            )),
            "resting 7501 session 5 must drop once acked_at + session_stale_secs elapses"
        );
    }

    #[test]
    fn ctrl_c_interrupt_clears_borrowed_hook_progress() {
        use crate::session::osc52::ProgramState;

        let store = AgentSessionStore::new();

        // Session 21: Waiting Hook with borrowed 7501 progress=40 -> Ctrl-C flips to Idle and clears progress.
        store.apply_hook(
            "claude-code",
            "hk-wait-ctrlc",
            Some(21),
            Update {
                state: Some(AgentState::Waiting),
                detail: Some("idle_prompt".into()),
                ..Default::default()
            },
            false,
            false,
        );
        let mut p21 = osc_report(ProgramState::Working);
        p21.app = Some("cargo".into());
        p21.progress = Some(40);
        store.apply_program_status(21, p21, false);
        assert_eq!(
            store.snapshot("claude-code", "hk-wait-ctrlc").unwrap().progress,
            Some(40)
        );

        let changed = store.on_terminal_input(21, b"\x03");
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].state, AgentState::Idle);
        assert_eq!(changed[0].detail, None);
        assert_eq!(
            changed[0].progress, None,
            "Ctrl-C interrupt from Waiting to Idle must clear stale borrowed progress"
        );
        assert_eq!(
            store.snapshot("claude-code", "hk-wait-ctrlc").unwrap().progress,
            None
        );

        // Session 22: Waiting Hook with borrowed progress=40 -> Enter flips to Working and keeps progress.
        store.apply_hook(
            "claude-code",
            "hk-wait-enter",
            Some(22),
            Update {
                state: Some(AgentState::Waiting),
                detail: Some("idle_prompt".into()),
                ..Default::default()
            },
            false,
            false,
        );
        let mut p22 = osc_report(ProgramState::Working);
        p22.app = Some("cargo".into());
        p22.progress = Some(40);
        store.apply_program_status(22, p22, false);

        let enter_changed = store.on_terminal_input(22, b"\r");
        assert_eq!(enter_changed.len(), 1);
        assert_eq!(enter_changed[0].state, AgentState::Working);
        assert_eq!(enter_changed[0].progress, Some(40));
    }

    #[test]
    fn ack_program_table_fast_path_and_done_winner_rearm() {
        use crate::session::osc52::ProgramState;

        let store = AgentSessionStore::new();

        // 1) Fast path (!cleared_any): keystrokes/attach update acked_at in place without bumping revision_seq.
        let mut w = osc_report(ProgramState::Working);
        w.app = Some("cargo".into());
        store.apply_program_status(30, w, false);
        let rev_before = store
            .list_visible()
            .into_iter()
            .find(|s| s.session == Some(30))
            .unwrap()
            .revision;
        let seq_before = store.revision_seq.load(Ordering::SeqCst);

        assert!(store.on_terminal_input(30, b"a").is_empty());
        assert!(store.on_session_attached(30).is_empty());
        assert_eq!(
            store.revision_seq.load(Ordering::SeqCst),
            seq_before,
            "ack without unread_done clear must not bump revision_seq"
        );
        let proj = store
            .list_visible()
            .into_iter()
            .find(|s| s.session == Some(30))
            .unwrap();
        assert_eq!(proj.revision, rev_before);
        assert!(proj.acked_at > 0);

        // 2) cleared_any switching winner from Done (unread) to newer Idle resets last_aggregated_done so Done re-arms.
        let mut done_a = osc_report(ProgramState::Done);
        done_a.id = "a".into();
        done_a.app = Some("cargo".into());
        let out_a = store.apply_program_status(31, done_a, false);
        assert!(out_a.turn_completed.is_some());

        let mut idle_b = osc_report(ProgramState::Idle);
        idle_b.id = "b".into();
        idle_b.app = Some("make".into());
        let out_b = store.apply_program_status(31, idle_b, false);
        assert!(out_b.events.is_empty(), "unread Done (priority 2) still beats newer Idle (priority 1)");

        let att_events = store.on_session_attached(31);
        assert_eq!(att_events.len(), 2, "winner should switch from cargo Done to make Idle: {att_events:?}");
        assert!(matches!(
            &att_events[0],
            ServerMsg::AgentEvent {
                agent_id,
                state: AgentState::Done,
                ..
            } if agent_id == "cargo"
        ));
        assert!(matches!(
            &att_events[1],
            ServerMsg::AgentEvent {
                agent_id,
                state: AgentState::Idle,
                unread_done: false,
                ..
            } if agent_id == "make"
        ));

        let mut done_b = osc_report(ProgramState::Done);
        done_b.id = "b".into();
        done_b.app = Some("make".into());
        let out_b_done = store.apply_program_status(31, done_b, false);
        assert_eq!(
            out_b_done.turn_completed,
            Some((31, "make".into(), "osc7501-31".into())),
            "last_aggregated_done must have been reset when ack switched winner to Idle"
        );
    }

    #[test]
    fn hook_takeover_clears_program_unread_done_and_empty_app_normalizes_to_none() {
        use crate::session::osc52::ProgramState;

        let store = AgentSessionStore::new();

        // 1) Hook takeover clears unread_done on existing 7501 tasks alongside last_aggregated_done.
        let mut d = osc_report(ProgramState::Done);
        d.app = Some("cargo".into());
        store.apply_program_status(32, d, false);
        assert!(store.program_status.lock().unwrap()[&32].tasks[""].unread_done);

        store.apply_hook(
            "claude-code",
            "hk32",
            Some(32),
            Update {
                state: Some(AgentState::Working),
                ..Default::default()
            },
            true,
            false,
        );
        {
            let map = store.program_status.lock().unwrap();
            let table = map.get(&32).unwrap();
            assert!(!table.last_aggregated_done);
            assert!(table.tasks.values().all(|t| !t.unread_done));
        }

        // 2) Direct caller passing Some("") or Some("   ") normalizes to None and inherits active app.
        let mut w1 = osc_report(ProgramState::Working);
        w1.app = Some("cargo".into());
        store.apply_program_status(33, w1, false);

        let mut w_ws = osc_report(ProgramState::Working);
        w_ws.app = Some("   ".into());
        assert!(store.apply_program_status(33, w_ws, false).events.is_empty());
        assert_eq!(
            store
                .list_visible()
                .into_iter()
                .find(|s| s.session == Some(33))
                .unwrap()
                .agent_id,
            "cargo"
        );

        let mut w_empty = osc_report(ProgramState::Working);
        w_empty.app = Some(String::new());
        assert!(store.apply_program_status(33, w_empty, false).events.is_empty());
        assert_eq!(
            store
                .list_visible()
                .into_iter()
                .find(|s| s.session == Some(33))
                .unwrap()
                .agent_id,
            "cargo"
        );

        let mut w_trimmed = osc_report(ProgramState::Working);
        w_trimmed.app = Some("  terraform  ".into());
        store.apply_program_status(33, w_trimmed, false);
        assert_eq!(
            store
                .list_visible()
                .into_iter()
                .find(|s| s.session == Some(33))
                .unwrap()
                .agent_id,
            "terraform"
        );
    }
}
