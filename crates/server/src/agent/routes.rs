//! agent 集成的 HTTP 面。
//!
//! 走 `/api/` 而不是控制消息:这些请求**与会话无关、低频、且客户端在 socket 起来
//! 之前就要用**(设置页一打开就要看到列表)。更硬的理由是协议 X3 —— 新增
//! client→server 控制消息是破坏性变更,要 bump proto 并让所有已打开的页面全断;
//! 为一个可以用 HTTP 表达的低频请求付这个代价不值。

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;

use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Path, Query, RawQuery};

use crate::agent::apply::ApplyError;
use crate::agent::detect::DetectEnv;
use crate::agent::edit::{ConfigEdit, InstallCtx};
use crate::agent::ops::{self, MutateResult};
use crate::agent::store::{AgentSessionStore, AnswerResult, Decision, PendingRequest, Update};
use crate::app::{bearer_ok, AppState};

/// `GET /api/agents` —— 本机装了哪些 agent、我方集成是什么状态。
pub async fn list(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !bearer_ok(&headers, &state.token) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let port = state.listen_port;
    // 扫描要读若干配置文件和 PATH,是阻塞 IO,不能占着 async 执行器
    match tokio::task::spawn_blocking(move || crate::agent::scan(&DetectEnv::current(), port)).await
    {
        Ok(agents) => Json(serde_json::json!({ "agents": agents })).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "agent 扫描任务失败");
            (StatusCode::INTERNAL_SERVER_ERROR, "agent scan failed").into_response()
        }
    }
}

/// 一条编辑的对外投影。不直接序列化 `EditOp` —— 那是内部结构,客户端不该依赖它
/// (R13:客户端中立)。
fn describe(e: &ConfigEdit) -> serde_json::Value {
    let (action, event, spec) = ops::describe_edit(e);
    serde_json::json!({
        "path": e.path.to_string_lossy(),
        "action": action,
        "event": event,
        "spec": spec,
    })
}

fn ctx_for(state: &AppState, id: &str, include_blocking: bool) -> Option<(&'static dyn crate::agent::AgentAdapter, InstallCtx)> {
    let adapter = crate::agent::find(id)?;
    Some((
        adapter,
        InstallCtx {
            home: DetectEnv::current_home(),
            port: state.listen_port,
            include_blocking,
        },
    ))
}

/// 装决策类 hook 会覆盖别家的决策(实测:最后注册的赢),所以默认只在**没有冲突**
/// 时才带上它;有冲突时要客户端显式 `?blocking=1`,并且它应当先把 conflicts 给
/// 用户看过。
fn wants_blocking(state: &AppState, id: &str, explicit: Option<bool>) -> bool {
    if let Some(v) = explicit {
        return v;
    }
    crate::agent::find(id)
        .map(|a| ops::wants_blocking(a, &DetectEnv::current_home(), state.listen_port))
        .unwrap_or(false)
}

/// `GET /api/agents/{id}/plan` —— 预演。只读,返回将要做的编辑。
///
/// 装 hook 改的是**用户的**文件,所以必须能先看后装。
pub async fn plan(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !bearer_ok(&headers, &state.token) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let blocking = wants_blocking(&state, &id, None);
    let Some((adapter, ctx)) = ctx_for(&state, &id, blocking) else {
        return (StatusCode::NOT_FOUND, "no such agent").into_response();
    };
    let uninstall_ctx = InstallCtx { include_blocking: true, ..ctx.clone() };
    match (adapter.plan_install(&ctx), adapter.plan_uninstall(&uninstall_ctx)) {
        (Ok(install), Ok(uninstall)) => Json(serde_json::json!({
            "install": install.iter().map(describe).collect::<Vec<_>>(),
            "uninstall": uninstall.iter().map(describe).collect::<Vec<_>>(),
            "include_blocking": blocking,
            "install_enabled": state.agents.install_enabled,
        }))
        .into_response(),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "plan failed").into_response(),
    }
}

pub async fn install(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    mutate(state, id, headers, true).await
}

pub async fn uninstall(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    mutate(state, id, headers, false).await
}

/// `POST /api/agents/{id}/purge` —— 清空:删掉这家配置里**所有**我方 hook。
///
/// 卸载只认当前版本托管的那些事件;旧版本装过的事件、异常中断留下的半截条目,
/// 只有这个够得着(见 `EditOp::PurgeOurs`)。
///
/// **不受 `install_enabled` 门控**:它只会删我们自己写的东西,而关掉安装开关的
/// 部署恰恰最需要一个清理残留的出口。备份照做。
pub async fn purge(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !bearer_ok(&headers, &state.token) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let Some(adapter) = crate::agent::find(&id) else {
        return (StatusCode::NOT_FOUND, "no such agent").into_response();
    };
    let home = DetectEnv::current_home();
    run_mutate(move || {
        ops::purge(adapter, &home).map(|outcomes| MutateResult { include_blocking: true, outcomes })
    })
    .await
}

async fn mutate(state: AppState, id: String, headers: HeaderMap, installing: bool) -> Response {
    if !bearer_ok(&headers, &state.token) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let Some(adapter) = crate::agent::find(&id) else {
        return (StatusCode::NOT_FOUND, "no such agent").into_response();
    };
    let home = DetectEnv::current_home();
    let port = state.listen_port;
    let enabled = state.agents.install_enabled;
    run_mutate(move || {
        if installing {
            ops::install(adapter, &home, port, enabled)
        } else {
            ops::uninstall(adapter, &home, port, enabled)
        }
    })
    .await
}

async fn run_mutate<F>(op: F) -> Response
where
    F: FnOnce() -> Result<MutateResult, ApplyError> + Send + 'static,
{
    // 落盘是阻塞 IO
    match tokio::task::spawn_blocking(op).await {
        Ok(Ok(res)) => Json(serde_json::json!({
            "changed": res.outcomes.iter().any(|o| o.changed),
            "include_blocking": res.include_blocking,
            "files": res.outcomes.iter().map(|o| serde_json::json!({
                "path": o.path.to_string_lossy(),
                "changed": o.changed,
                "backup": o.backup.as_ref().map(|p| p.to_string_lossy()),
            })).collect::<Vec<_>>(),
        }))
        .into_response(),
        Ok(Err(e)) => {
            let code = match e {
                // 开关关着是「你没开这个功能」,不是服务器出错
                ApplyError::Disabled => StatusCode::FORBIDDEN,
                ApplyError::Invalid { .. } => StatusCode::CONFLICT,
                ApplyError::Io { .. } => StatusCode::INTERNAL_SERVER_ERROR,
            };
            tracing::warn!(error = %e, "agent 集成写入失败");
            (code, e.to_string()).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "agent 集成写入任务失败");
            (StatusCode::INTERNAL_SERVER_ERROR, "apply task failed").into_response()
        }
    }
}

/// `GET /api/agents/sessions` —— agent 会话全量快照。
///
/// 客户端页面加载时、以及**每次重连后**都拉一次这个,不做增量对账(R6)。增量只由
/// `AgentEvent` 广播承担,断线期间漏掉的事件靠这次全量拉取补齐。
pub async fn sessions(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !bearer_ok(&headers, &state.token) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    Json(serde_json::json!({
        "sessions": state.agent_sessions.list_visible(),
        "transcript_enabled": state.agents.transcript_enabled,
    })).into_response()
}

/// 认不出的调用一律 **200 + 空体**,而不是 4xx。
///
/// 这是实测教训。原先返回 401/400/404,结果 Claude Code 每轮都往用户脸上打一行
/// `Stop hook error: HTTP 401 from http://127.0.0.1:7683/hook/claude-code/stop` ——
/// 因为 agent 把 hook 的非 2xx 当成错误显示。
///
/// 而「不是托管会话打来的」是**完全正常**的事,不是错误:hook 装在用户级全局配置里,
/// 这台机器上每一个 Claude 会话都会触发它,其中绝大多数不是从 gateterm 里起的。
/// 把设计上必然发生的事报成错误,等于让用户天天看红字。
///
/// `200` + 空体对 agent 的语义恰好是「收到了,没有决定」,它照常走自己的流程。诊断
/// 信息也没丢:服务端按节流打日志,`GET /api/agents` 的自检也照样能报出装了却连不上。
fn ignored() -> Response {
    (StatusCode::OK, Json(serde_json::json!({}))).into_response()
}

/// 节流日志。每个工具调用都会来一次,不节流就是自己刷自己的日志。
fn log_ignored(reason: &str) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    const EVERY_SECS: u64 = 60;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let last = LAST.load(Ordering::Relaxed);
    if now.saturating_sub(last) >= EVERY_SECS
        && LAST.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok()
    {
        tracing::debug!(reason, "忽略了一个认不出的 hook 调用(60 秒内只记一条)");
    }
}

/// hook 请求体允许读入内存并解析的最大字节数。
///
/// `PostToolUse` 会带完整的 `tool_response`(例如 `Read` 大文件或 base64 图片),
/// 512 KiB 很容易撞线。16 MiB 覆盖绝大多数真实工具输出,且仅在回环+鉴权通过后分配;
/// 超出上限时不回 413,而是 O(1) 内存排空后安静回 200 `{}`。
pub const MAX_HOOK_BODY_BYTES: usize = 16 * 1024 * 1024;

/// 超过解析上限或被忽略时,最多排空多少字节以让本地 HTTP/1.1 客户端体面收到 200
/// (避免 Windows 回环上未读完就关连接触发 WSAECONNABORTED / ECONNRESET)。
pub(crate) const MAX_HOOK_DRAIN_BYTES: usize = 128 * 1024 * 1024;

/// 读/排空单个 hook 请求体的总超时,防异常本地客户端永久占住 handler。
const HOOK_BODY_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

enum HookBody {
    Buffered(Vec<u8>),
    TooLarge,
    ReadError,
}

async fn drain_stream<S>(mut stream: S, max_drain_bytes: usize, timeout: std::time::Duration)
where
    S: futures_util::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Unpin,
{
    use futures_util::StreamExt;
    let _ = tokio::time::timeout(timeout, async {
        let mut drained = 0usize;
        while let Some(chunk) = stream.next().await {
            let Ok(bytes) = chunk else { break };
            drained = drained.saturating_add(bytes.len());
            if drained > max_drain_bytes {
                break;
            }
        }
    })
    .await;
}

async fn drain_body(body: axum::body::Body) {
    drain_stream(body.into_data_stream(), MAX_HOOK_DRAIN_BYTES, HOOK_BODY_READ_TIMEOUT).await;
}

async fn read_hook_body(headers: &HeaderMap, body: axum::body::Body) -> HookBody {
    let content_length = headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    read_hook_body_with_limits(
        content_length,
        body.into_data_stream(),
        MAX_HOOK_BODY_BYTES,
        MAX_HOOK_DRAIN_BYTES,
        HOOK_BODY_READ_TIMEOUT,
    )
    .await
}

async fn read_hook_body_with_limits<S>(
    content_length: Option<u64>,
    mut stream: S,
    max_body_bytes: usize,
    max_drain_bytes: usize,
    timeout: std::time::Duration,
) -> HookBody
where
    S: futures_util::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Unpin,
{
    use futures_util::StreamExt;
    if content_length.is_some_and(|len| len > max_body_bytes as u64) {
        drain_stream(stream, max_drain_bytes, timeout).await;
        return HookBody::TooLarge;
    }
    let deadline = tokio::time::Instant::now() + timeout;
    let initial_cap = content_length
        .and_then(|len| usize::try_from(len).ok())
        .map_or(0, |len| len.min(64 * 1024));
    let mut buf = Vec::with_capacity(initial_cap);
    let mut overflowed_bytes = 0usize;
    let mut overflowed = false;
    loop {
        let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
            return if overflowed { HookBody::TooLarge } else { HookBody::ReadError };
        };
        match tokio::time::timeout(remaining, stream.next()).await {
            Ok(Some(Ok(chunk))) => {
                if overflowed {
                    overflowed_bytes = overflowed_bytes.saturating_add(chunk.len());
                    if overflowed_bytes > max_drain_bytes {
                        return HookBody::TooLarge;
                    }
                    continue;
                }
                if buf.len().saturating_add(chunk.len()) > max_body_bytes {
                    overflowed_bytes = buf.len().saturating_add(chunk.len());
                    // 立刻释放已缓冲的内存,剩余帧在 O(1) 内存下排空
                    buf = Vec::new();
                    overflowed = true;
                    if overflowed_bytes > max_drain_bytes {
                        return HookBody::TooLarge;
                    }
                    continue;
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(Some(Err(_))) | Err(_) => {
                return if overflowed { HookBody::TooLarge } else { HookBody::ReadError };
            }
            Ok(None) => {
                return if overflowed { HookBody::TooLarge } else { HookBody::Buffered(buf) };
            }
        }
    }
}

fn should_skip_hook_field(key: &str, keep_tool_input: bool) -> bool {
    matches!(
        key,
        "tool_response"
            | "toolResponse"
            | "tool_result"
            | "toolResult"
            | "tool_output"
            | "toolOutput"
    ) || (!keep_tool_input && matches!(key, "tool_input" | "toolInput"))
}

struct HookObjectSeed {
    keep_tool_input: bool,
}

impl<'de> serde::de::DeserializeSeed<'de> for HookObjectSeed {
    type Value = serde_json::Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct HookObjectVisitor {
            keep_tool_input: bool,
        }

        impl<'de> serde::de::Visitor<'de> for HookObjectVisitor {
            type Value = serde_json::Value;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut out = serde_json::Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if should_skip_hook_field(&key, self.keep_tool_input) {
                        let _ = map.next_value::<serde::de::IgnoredAny>()?;
                    } else {
                        let val = map.next_value::<serde_json::Value>()?;
                        out.insert(key, val);
                    }
                }
                Ok(serde_json::Value::Object(out))
            }
        }

        deserializer.deserialize_map(HookObjectVisitor {
            keep_tool_input: self.keep_tool_input,
        })
    }
}

/// 解析 hook JSON 载荷,顺手跳过服务端用不到的超大工具输出(`tool_response` 等),
/// 避免把数 MB 的文件内容/base64 图片再拷贝一份进 `serde_json::Value`。
fn parse_hook_payload(
    bytes: &[u8],
    keep_tool_input: bool,
) -> Result<serde_json::Value, serde_json::Error> {
    if bytes.is_empty() {
        return Ok(serde_json::json!({}));
    }
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{') {
        use serde::de::DeserializeSeed;
        let mut de = serde_json::Deserializer::from_slice(bytes);
        let value = HookObjectSeed { keep_tool_input }.deserialize(&mut de)?;
        de.end()?;
        return Ok(value);
    }
    serde_json::from_slice(bytes)
}

/// `POST /hook/{agent}/{event}` —— agent 打进来的地方。
///
/// 这是**第三方入口**,不属于客户端控制面,因此:
/// - 用的是独立的 hook 密钥,不是客户端那个 bearer token;
/// - 只认回环地址,主监听是不是 0.0.0.0 都一样;
/// - **认不出或超大的请求一律排空后安静收下**(见 `ignored`),包括没鉴权、没会话头、
///   不认识的 agent、坏 JSON、超限 body。安全性由「什么都不做」保证,而不是由回 4xx 保证。
pub async fn hook(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((agent, event_slug)): Path<(String, String)>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Response {
    // 只认回环。hook payload 里有 tool_input(命令原文、文件路径),不对外开。
    // 这一条保留 403:非回环的东西不是 agent,不需要对它安静,也不必读它的 body。
    if !peer.ip().is_loopback() {
        tracing::warn!(%peer, "非回环地址访问 hook 面,拒绝");
        return StatusCode::FORBIDDEN.into_response();
    }
    // hook 密钥。拿不到 = 不是我们托管的会话里跑的 agent —— 正常情况,先排空再安静收下。
    let ok = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|v| v == crate::agent::store::hook_token());
    if !ok {
        log_ignored("no-or-bad-token");
        drain_body(body).await;
        return ignored();
    }
    // 关联到哪个托管会话。**不校验会话是否还活着** —— 会话刚没、hook 还在路上是
    // 正常的时序,交给清理去收(见 store::decide),不必在这里制造一个失败。
    // 对带共享守护进程的 agent(如 app-server),请求头里的会话 id 可能是首次拉起守护进程
    // 的旧终端,由 `process::resolve_session` 结合当前存活终端修正。
    let header_session = headers
        .get("X-Gateterm-Session")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&id| id > 0);

    let Some(adapter) = crate::agent::find(&agent) else {
        log_ignored("unknown-agent");
        drain_body(body).await;
        return ignored();
    };

    if adapter.process_watch().is_none() && header_session.is_none() {
        log_ignored("no-session-header");
        drain_body(body).await;
        return ignored();
    }

    let event = crate::agent::edit::event_of_slug(&event_slug);
    let is_blocking = adapter.is_blocking(&event);

    let raw_body = match read_hook_body(&headers, body).await {
        HookBody::Buffered(buf) => buf,
        HookBody::TooLarge => {
            log_ignored("payload-too-large");
            return ignored();
        }
        HookBody::ReadError => {
            log_ignored("body-read-error");
            return ignored();
        }
    };

    let payload = match parse_hook_payload(&raw_body, is_blocking) {
        Ok(v) => v,
        Err(_) => {
            log_ignored("bad-json");
            return ignored();
        }
    };
    drop(raw_body);

    if !adapter.accepts_payload(&payload) {
        log_ignored("foreign-agent-payload");
        return ignored();
    }
    let update = if is_blocking {
        None
    } else {
        let Some(update) = adapter.parse(&event, &payload) else {
            // 认不出的事件:收下,忽略,回 200。不认识不是错误。
            tracing::debug!(agent = %agent, event = %event, "忽略未知 hook 事件");
            return ignored();
        };
        Some(update)
    };
    let agent_session_id = adapter.agent_session_id(&payload).unwrap_or_else(|| "default".to_string());
    let Some(session) = super::process::resolve_session(
        &state,
        adapter,
        &agent_session_id,
        &event,
        &payload,
        header_session,
    )
    .await
    else {
        log_ignored("no-session-header");
        return ignored();
    };

    if is_blocking {
        return blocking_hook(&state, adapter, &agent_session_id, session, &payload).await;
    }
    let mut update = update.expect("checked non-blocking update above");
    let explicit_hook_title = update.title.take();

    let turn_completed = update
        .state
        .is_some_and(|st| crate::cloud::notifier::is_turn_completed(&event, &payload, st));
    let mark_unread = turn_completed
        && !state
            .manager
            .get(session)
            .is_some_and(|s| s.attached_clients() > 0);
    let outcome = state.agent_sessions.apply_hook(
        adapter.id(),
        &agent_session_id,
        Some(session),
        update,
        supersedes(&event),
        mark_unread,
    );
    let snapshot = outcome.snapshot;
    for msg in outcome.events {
        state.manager.publish(msg);
    }
    super::title::on_hook_event(
        &state,
        adapter,
        &snapshot,
        &event,
        &payload,
        explicit_hook_title.as_deref(),
    );
    if crate::cloud::notifier::is_turn_completed(&event, &payload, snapshot.state) {
        state.manager.turn_completed(session, adapter.id(), &agent_session_id);
    }
    super::process::watch_agent(&state, adapter, &snapshot, &event).await;
    match adapter.telemetry_reply() {
        Some(body) => (StatusCode::OK, Json(body)).into_response(),
        None => StatusCode::OK.into_response(),
    }
}

/// 这个事件能不能顶替同一终端里同家 agent 的旧会话(见 `AgentSessionStore::apply_superseding`)。
///
/// 只认「用户直接驱动」的两种:会话开始、用户提交提示词。子代理不会发这两种,所以
/// 它们用自己的会话 id 发来的工具事件不会把主会话挤掉。
fn supersedes(event: &str) -> bool {
    matches!(event, "SessionStart" | "UserPromptSubmit")
}

/// 挂起项的看守。
///
/// **这是本功能里最容易漏掉的一件事**:agent 侧断开连接(它超时了、崩了、用户
/// Ctrl-C 了)时,axum 会把这个 handler 的 future 直接丢掉 —— `await` 之后的代码
/// 一行都不会跑。只有 `Drop` 能保证挂起项被摘掉,否则它会一直挂到 590 秒,而客户端
/// 上会显示一个永远等不到答复的「有事找你」。
struct PendingGuard {
    store: std::sync::Arc<AgentSessionStore>,
    manager: std::sync::Arc<crate::session::manager::SessionManager>,
    id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if let Some(meta) = self.store.remove_pending(&self.id)
            && let Some(s) = self.store.snapshot(&meta.agent_id, &meta.agent_session_id)
        {
            self.manager.publish(s.to_msg());
        }
    }
}

async fn blocking_hook(
    state: &AppState,
    adapter: &dyn crate::agent::AgentAdapter,
    agent_session_id: &str,
    session: u64,
    payload: &serde_json::Value,
) -> Response {
    let tool_name = payload
        .get("tool_name")
        .or_else(|| payload.get("toolName"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    // 先确保会话存在,并把工具名带进去 —— 广播出去的 `AgentEvent.detail` 就是它。
    // 命令原文(`tool_input`)**不进广播**:控制通道有 4 KiB 上限且不许走大块数据
    // (协议 §10 / R4),客户端要详情就去拉 `/api/agents/pending`。
    let outcome = state.agent_sessions.apply_hook(
        adapter.id(),
        agent_session_id,
        Some(session),
        Update { detail: tool_name.clone(), ..Default::default() },
        false,
        false,
    );
    for msg in outcome.events {
        if let gateterm_protocol::ServerMsg::AgentEvent {
            ref agent_session_id,
            state: gateterm_protocol::AgentState::Done,
            ..
        } = msg
            && agent_session_id.starts_with(crate::agent::store::OSC7501_SESSION_ID_PREFIX)
        {
            state.manager.publish(msg);
        }
    }
    if outcome.snapshot.state == gateterm_protocol::AgentState::Done {
        return Json(adapter.render(&Decision::NoDecision)).into_response();
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let id = uuid::Uuid::new_v4().simple().to_string();
    let meta = PendingRequest {
        id: id.clone(),
        agent_id: adapter.id().to_string(),
        agent_session_id: agent_session_id.to_string(),
        session: Some(session),
        tool_name,
        tool_input: payload
            .get("tool_input")
            .or_else(|| payload.get("toolInput"))
            .cloned()
            .unwrap_or(serde_json::Value::Null),
        created_at: now,
        expires_at: now + state.agents.pending_timeout_secs,
    };

    let rx = state.agent_sessions.insert_pending(meta);
    let guard = PendingGuard { store: state.agent_sessions.clone(), manager: state.manager.clone(), id: id.clone() };
    if let Some(s) = state.agent_sessions.snapshot(adapter.id(), agent_session_id) {
        state.manager.publish(s.to_msg());
        super::process::watch_agent(state, adapter, &s, "PermissionRequest").await;
    }

    // 我们的超时必须短于写进 hook 的那个(600 秒):超时由我们主动写「无决定」,
    // 而不是让 Claude 那头自己超时 —— 行为一样,但这样我们知道发生了什么。
    let wait = std::time::Duration::from_secs(state.agents.pending_timeout_secs);
    let decision = match tokio::time::timeout(wait, rx).await {
        Ok(Ok(d)) => d,
        // 超时,或者答复端被丢弃 —— 一律「无决定」,绝不代替用户 allow/deny
        _ => {
            tracing::info!(pending = %id, "挂起请求未获答复,回落为无决定");
            Decision::NoDecision
        }
    };
    drop(guard);
    Json(adapter.render(&decision)).into_response()
}

#[derive(serde::Deserialize)]
pub struct AnswerBody {
    pub pending_id: String,
    /// `"allow"` | `"deny"`。其他值一律 400 —— 不猜。
    pub decision: String,
    #[serde(default)]
    pub message: Option<String>,
    /// 改写后的工具入参。回答选择题时用它把答案带回去(见 `store::Decision`)。
    #[serde(default)]
    pub updated_input: Option<serde_json::Value>,
}

fn parse_pending_session_id(raw: Option<&str>) -> Result<Option<u64>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let mut session_id = None;
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == "session_id" {
            let parsed = v
                .parse::<u64>()
                .map_err(|_| format!("invalid session_id: {v}"))?;
            session_id = Some(parsed);
        }
    }
    Ok(session_id)
}

/// `GET /api/agents/pending` —— 当前有哪些请求在等人。
pub async fn pending(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
) -> Response {
    if !bearer_ok(&headers, &state.token) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let session_id = match parse_pending_session_id(raw_query.as_deref()) {
        Ok(id) => id,
        Err(msg) => return (StatusCode::BAD_REQUEST, msg).into_response(),
    };
    Json(serde_json::json!({
        "pending": crate::mcp::service::list_pending_approvals(&state, session_id)
    }))
    .into_response()
}

/// `POST /api/agents/answer` —— 替 agent 拍板。
///
/// 走 HTTP 而不是控制消息:新增 client→server 消息类型按 X3 是破坏性变更,要 bump
/// proto 并让所有已打开的页面全断。`pending_id` 就是协议 C5 说的「自然键」。
pub async fn answer(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<AnswerBody>,
) -> Response {
    if !bearer_ok(&headers, &state.token) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let decision = match body.decision.as_str() {
        "allow" => Decision::Allow { message: body.message, updated_input: body.updated_input },
        "deny" => Decision::Deny { message: body.message },
        other => {
            return (StatusCode::BAD_REQUEST, format!("unknown decision: {other}")).into_response()
        }
    };
    match state.agent_sessions.answer(&body.pending_id, decision) {
        AnswerResult::Ok => StatusCode::OK.into_response(),
        AnswerResult::NotFound => (StatusCode::NOT_FOUND, "no such pending request").into_response(),
        // 重复提交与「请求不存在」对客户端是两件事,不能混成同一个码
        AnswerResult::AlreadyAnswered => {
            (StatusCode::CONFLICT, "already answered").into_response()
        }
    }
}

#[derive(serde::Deserialize)]
pub struct MessagesQuery {
    pub agent_id: String,
    pub agent_session_id: String,
    /// 上次的游标,不透明串,原样带回来。缺省 = 首次加载,取最近的一窗。
    #[serde(default)]
    pub after: Option<String>,
    #[serde(default)]
    pub before: Option<String>,
}

/// 回落的原因。**必须是带类型的**,不能只回一个空列表。
///
/// 抄的是 orca 的 `source` + `fallbackReason`,而且是抄它的教训:他们有个 bug 就是
/// 这条没兜住 —— Windows 上 Codex 会话「聊天界面渲染出一个空 transcript」。
/// 空聊天框比说清原因更糟:用户会以为对话真的是空的,而不是「这里读不到」。
fn fell_back(reason: &str) -> Response {
    Json(serde_json::json!({ "source": "terminal", "reason": reason })).into_response()
}

#[derive(Debug, PartialEq, Eq)]
enum TranscriptResolution {
    UsePath { path: std::path::PathBuf, cache_update: bool },
    Fallback(&'static str),
}

/// Resolve the readable transcript path for a session, upgrading compact logs to fuller
/// siblings and distinguishing a freshly initialized session dir from an unreadable path.
fn resolve_transcript_for_read(
    adapter: &dyn crate::agent::AgentAdapter,
    home: &std::path::Path,
    agent_session_id: &str,
    reported: Option<&str>,
) -> TranscriptResolution {
    let reported = reported.filter(|s| !s.is_empty());
    if let Some(p) = reported {
        let reported_path = std::path::Path::new(p);
        if reported_path.is_file() {
            if let Some(preferred) = adapter.preferred_transcript_path(reported_path) {
                return TranscriptResolution::UsePath { path: preferred, cache_update: true };
            }
            return TranscriptResolution::UsePath {
                path: reported_path.to_path_buf(),
                cache_update: false,
            };
        }
    }
    if let Some(located) = adapter.locate_transcript(home, agent_session_id) {
        return TranscriptResolution::UsePath { path: located, cache_update: true };
    }
    if let Some(p) = reported {
        if adapter.is_pending_transcript(home, agent_session_id, std::path::Path::new(p)) {
            return TranscriptResolution::Fallback("no-transcript-path");
        }
        return TranscriptResolution::UsePath {
            path: std::path::PathBuf::from(p),
            cache_update: false,
        };
    }
    TranscriptResolution::Fallback("no-transcript-path")
}

const TRANSCRIPT_READ_RETRIES: usize = 2;
const TRANSCRIPT_READ_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(25);

fn is_transient_read_error(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound
            | std::io::ErrorKind::PermissionDenied
            | std::io::ErrorKind::Interrupted
    ) || (cfg!(windows) && e.raw_os_error() == Some(32))
}

fn read_with_retry<F>(mut op: F) -> std::io::Result<crate::agent::transcript::Window>
where
    F: FnMut() -> std::io::Result<crate::agent::transcript::Window>,
{
    for attempt in 0..=TRANSCRIPT_READ_RETRIES {
        match op() {
            Ok(window) => return Ok(window),
            Err(e) if attempt < TRANSCRIPT_READ_RETRIES && is_transient_read_error(&e) => {
                std::thread::sleep(TRANSCRIPT_READ_RETRY_DELAY);
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!("retry loop always returns on final attempt")
}

enum TranscriptReadOutcome {
    Window {
        window: crate::agent::transcript::Window,
        cache_path: Option<std::path::PathBuf>,
    },
    Fallback(&'static str),
    Unreadable {
        path: std::path::PathBuf,
        error: std::io::Error,
    },
}

/// `GET /api/agents/messages` —— 聊天视图的消息流。
///
/// 走 HTTP 不走控制通道:一段对话可以是几 MB,协议 R4 明令不许在控制通道走大块数据。
/// 增量由客户端在收到 `agent-event` 时带着游标来拉,不需要新的推送机制。
pub async fn messages(
    State(state): State<AppState>,
    Query(q): Query<MessagesQuery>,
    headers: HeaderMap,
) -> Response {
    if !bearer_ok(&headers, &state.token) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    if q.after.is_some() && q.before.is_some() {
        return (StatusCode::BAD_REQUEST, "use either after or before").into_response();
    }
    // 门控排在**一切之前**:关着的时候一个字节都不该读
    if !state.agents.transcript_enabled {
        return fell_back("disabled");
    }
    let Some(session) = state.agent_sessions.snapshot(&q.agent_id, &q.agent_session_id) else {
        return (StatusCode::NOT_FOUND, "no such agent session").into_response();
    };
    let Some(adapter) = crate::agent::find(&q.agent_id) else {
        return (StatusCode::NOT_FOUND, "no such agent").into_response();
    };
    if !adapter.supports_transcript() {
        return fell_back("unsupported-agent");
    }

    // 路径解析与读取都是阻塞 IO,统一放进 spawn_blocking
    let home = DetectEnv::current_home();
    let sid = q.agent_session_id.clone();
    let reported = session.transcript;
    let after = q.after.clone();
    let before = q.before.clone();
    let job = tokio::task::spawn_blocking(move || {
        let mut cache_path = None;
        let mut path = match resolve_transcript_for_read(adapter, &home, &sid, reported.as_deref()) {
            TranscriptResolution::Fallback(reason) => return TranscriptReadOutcome::Fallback(reason),
            TranscriptResolution::UsePath { path, cache_update } => {
                if cache_update {
                    cache_path = Some(path.clone());
                }
                path
            }
        };
        let read_once = |target: &std::path::Path| {
            let parse = |text: &str, base| adapter.parse_transcript(text, base);
            if let Some(before) = before.as_deref() {
                crate::agent::transcript::read_older_window(target, before, &parse)
            } else {
                crate::agent::transcript::read_window(target, after.as_deref(), &parse)
            }
        };
        let mut res = read_with_retry(|| read_once(&path));
        if let Err(ref e) = res
            && e.kind() == std::io::ErrorKind::NotFound
            && let Some(relocated) = adapter.locate_transcript(&home, &sid)
            && relocated != path
        {
            path = relocated.clone();
            cache_path = Some(relocated);
            res = read_with_retry(|| read_once(&path));
        }
        match res {
            Ok(window) => TranscriptReadOutcome::Window { window, cache_path },
            Err(error) => TranscriptReadOutcome::Unreadable { path, error },
        }
    });
    match job.await {
        Ok(TranscriptReadOutcome::Window { window, cache_path }) => {
            if let Some(p) = cache_path {
                state.agent_sessions.set_transcript(
                    &q.agent_id,
                    &q.agent_session_id,
                    p.to_string_lossy().to_string(),
                );
            }
            let mut v = serde_json::to_value(&window).unwrap_or_default();
            v["source"] = serde_json::json!("transcript");
            Json(v).into_response()
        }
        Ok(TranscriptReadOutcome::Fallback(reason)) => fell_back(reason),
        // 文件没了、权限不足、正好被换掉 —— 都不是错误,是「这次读不到」
        Ok(TranscriptReadOutcome::Unreadable { path, error }) => {
            tracing::warn!(
                agent = %q.agent_id,
                agent_session = %q.agent_session_id,
                path = %path.display(),
                error = %error,
                "读 transcript 失败,回落到终端"
            );
            fell_back("unreadable")
        }
        Err(e) => {
            tracing::error!(
                agent = %q.agent_id,
                agent_session = %q.agent_session_id,
                error = %e,
                "读 transcript 的任务失败"
            );
            fell_back("unreadable")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn resolve_transcript_falls_back_to_locate_and_detects_pending_session() {
        let home = tempfile::tempdir().unwrap();
        let agy = crate::agent::find("antigravity").unwrap();
        let claude = crate::agent::find("claude-code").unwrap();

        let logs = home
            .path()
            .join(".gemini/antigravity-cli/brain/agy-ready/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        let full = logs.join("transcript_full.jsonl");
        fs::write(&full, "").unwrap();
        let stale = home.path().join("stale/transcript_full.jsonl");
        assert_eq!(
            resolve_transcript_for_read(agy, home.path(), "agy-ready", Some(&stale.to_string_lossy())),
            TranscriptResolution::UsePath { path: full, cache_update: true }
        );

        let fresh_brain = home.path().join(".gemini/antigravity-cli/brain/agy-fresh");
        fs::create_dir_all(&fresh_brain).unwrap();
        let unflushed = fresh_brain.join(".system_generated/logs/transcript_full.jsonl");
        assert_eq!(
            resolve_transcript_for_read(agy, home.path(), "agy-fresh", Some(&unflushed.to_string_lossy())),
            TranscriptResolution::Fallback("no-transcript-path")
        );

        assert_eq!(
            resolve_transcript_for_read(claude, home.path(), "c-1", Some("/definitely/not/here.jsonl")),
            TranscriptResolution::UsePath {
                path: PathBuf::from("/definitely/not/here.jsonl"),
                cache_update: false,
            }
        );
    }

    #[test]
    fn read_with_retry_handles_transient_and_permanent_errors() {
        use std::io::ErrorKind;

        let empty_window = || crate::agent::transcript::Window {
            messages: Vec::new(),
            cursor: "0.0".into(),
            reset: false,
            more: false,
            older_cursor: None,
        };

        let mut attempts = 0usize;
        let ok = read_with_retry(|| {
            attempts += 1;
            match attempts {
                1 => Err(std::io::Error::new(ErrorKind::NotFound, "not flushed yet")),
                2 => Err(std::io::Error::new(ErrorKind::PermissionDenied, "locked")),
                _ => Ok(empty_window()),
            }
        });
        assert!(ok.is_ok());
        assert_eq!(attempts, 3);

        let mut intr_attempts = 0usize;
        let intr_ok = read_with_retry(|| {
            intr_attempts += 1;
            if intr_attempts == 1 {
                Err(std::io::Error::new(ErrorKind::Interrupted, "eintr"))
            } else {
                Ok(empty_window())
            }
        });
        assert!(intr_ok.is_ok());
        assert_eq!(intr_attempts, 2);

        #[cfg(windows)]
        {
            let mut win_attempts = 0usize;
            let win_ok = read_with_retry(|| {
                win_attempts += 1;
                if win_attempts == 1 {
                    Err(std::io::Error::from_raw_os_error(32))
                } else {
                    Ok(empty_window())
                }
            });
            assert!(win_ok.is_ok());
            assert_eq!(win_attempts, 2);
        }

        #[cfg(unix)]
        {
            let mut unix_attempts = 0usize;
            let unix_epipe = read_with_retry(|| {
                unix_attempts += 1;
                Err(std::io::Error::from_raw_os_error(32))
            });
            assert_eq!(unix_epipe.unwrap_err().raw_os_error(), Some(32));
            assert_eq!(unix_attempts, 1);
        }

        let mut perm_attempts = 0usize;
        let perm = read_with_retry(|| {
            perm_attempts += 1;
            Err(std::io::Error::new(ErrorKind::InvalidData, "corrupt"))
        });
        assert_eq!(perm.unwrap_err().kind(), ErrorKind::InvalidData);
        assert_eq!(perm_attempts, 1);
    }

    #[test]
    fn parse_hook_payload_skips_heavy_tool_outputs_and_preserves_metadata() {
        let raw = br#"{
            "session_id": "s1",
            "tool_name": "Read",
            "tool_input": {"file_path": "/a.rs"},
            "tool_response": {"content": "very large output"},
            "toolOutput": "also ignored",
            "cwd": "/repo",
            "transcript_path": "/tmp/s1.jsonl"
        }"#;

        let telemetry = parse_hook_payload(raw, false).unwrap();
        assert_eq!(telemetry["session_id"], "s1");
        assert_eq!(telemetry["tool_name"], "Read");
        assert_eq!(telemetry["cwd"], "/repo");
        assert_eq!(telemetry["transcript_path"], "/tmp/s1.jsonl");
        assert!(telemetry.get("tool_response").is_none());
        assert!(telemetry.get("toolOutput").is_none());
        assert!(telemetry.get("tool_input").is_none());

        let blocking = parse_hook_payload(raw, true).unwrap();
        assert_eq!(blocking["tool_input"]["file_path"], "/a.rs");
        assert!(blocking.get("tool_response").is_none());

        assert_eq!(parse_hook_payload(b"", false).unwrap(), serde_json::json!({}));
        assert!(parse_hook_payload(b"{ nope", false).is_err());
        assert!(parse_hook_payload(b"{} trailing", false).is_err());
        assert!(parse_hook_payload(br#"{"tool_response": invalid}"#, false).is_err());
    }

    #[tokio::test]
    async fn read_hook_body_enforces_limit_and_drains_without_error() {
        use axum::body::Bytes;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let make_stream = |chunks: Vec<&'static [u8]>, seen: Arc<AtomicUsize>| {
            futures_util::stream::iter(chunks.into_iter().map(move |c| {
                seen.fetch_add(c.len(), Ordering::Relaxed);
                Ok::<Bytes, axum::Error>(Bytes::from_static(c))
            }))
        };

        // Exact limit fits and buffers.
        let seen = Arc::new(AtomicUsize::new(0));
        let res = read_hook_body_with_limits(
            Some(8),
            make_stream(vec![b"1234", b"5678"], seen.clone()),
            8,
            64,
            std::time::Duration::from_secs(1),
        )
        .await;
        match res {
            HookBody::Buffered(b) => assert_eq!(b, b"12345678"),
            _ => panic!("expected Buffered"),
        }
        assert_eq!(seen.load(Ordering::Relaxed), 8);

        // Chunked overflow (> max_body_bytes) drains remaining chunks and reports TooLarge.
        let seen = Arc::new(AtomicUsize::new(0));
        let res = read_hook_body_with_limits(
            None,
            make_stream(vec![b"1234", b"56789", b"abcdef"], seen.clone()),
            8,
            64,
            std::time::Duration::from_secs(1),
        )
        .await;
        assert!(matches!(res, HookBody::TooLarge));
        assert_eq!(seen.load(Ordering::Relaxed), 15, "all remaining chunks should be drained");

        // Declared Content-Length > max_body_bytes skips buffering and drains.
        let seen = Arc::new(AtomicUsize::new(0));
        let res = read_hook_body_with_limits(
            Some(15),
            make_stream(vec![b"12345", b"67890", b"abcde"], seen.clone()),
            8,
            64,
            std::time::Duration::from_secs(1),
        )
        .await;
        assert!(matches!(res, HookBody::TooLarge));
        assert_eq!(seen.load(Ordering::Relaxed), 15);
    }
}
