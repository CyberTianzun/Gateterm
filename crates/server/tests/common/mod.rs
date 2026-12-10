#![allow(dead_code)]

use futures_util::{SinkExt, StreamExt};
use gateterm_protocol::{ClientMsg, Frame, ServerMsg, CONTROL_CHANNEL, PROTO_VERSION};
use gateterm_server::app::{serve, AppState};
use gateterm_server::config::WindowSize;
use gateterm_server::session::manager::SessionManager;
use tokio_tungstenite::tungstenite::Message;

pub async fn start_test_server(token: &str) -> String {
    start_test_server_with_cap(token, 1 << 20).await
}

pub async fn start_test_server_with_cap(token: &str, cap: usize) -> String {
    start_test_server_with(token, cap, WindowSize::default()).await
}

pub async fn start_test_server_with(token: &str, cap: usize, window_size: WindowSize) -> String {
    let addr = start_test_server_at(token, cap, window_size, Vec::new()).await;
    format!("ws://{addr}/ws")
}

/// 起服务并返回监听地址,给需要打 HTTP 端点的测试用。
/// `specs` 是 config.toml 里的 `[[launcher]]`,空表示只有内置 provider。
pub async fn start_test_server_at(
    token: &str,
    cap: usize,
    window_size: WindowSize,
    specs: Vec<gateterm_server::config::LauncherSpec>,
) -> std::net::SocketAddr {
    start_test_server_with_agents(token, cap, window_size, specs, Default::default()).await
}

/// 同上,但可以指定 `[agents]` —— 挂起请求的超时必须能在测试里调短。
#[allow(dead_code)]
pub async fn start_test_server_with_agents(
    token: &str,
    cap: usize,
    window_size: WindowSize,
    specs: Vec<gateterm_server::config::LauncherSpec>,
    agents: gateterm_server::config::AgentsConfig,
) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = AppState {
        manager: SessionManager::new(cap, window_size),
        token: token.into(),
        launchers: std::sync::Arc::new(gateterm_server::launcher::providers(&specs)),
        listen_port: addr.port(),
        agents,
        agent_sessions: std::sync::Arc::new(gateterm_server::agent::store::AgentSessionStore::new()),
        cloud: Default::default(),
        web_title: Default::default(),
        mcp: Default::default(),
        files: Default::default(),
        preview_tickets: std::sync::Arc::new(
            gateterm_server::files::tickets::PreviewTicketStore::new(),
        ),
    };
    tokio::spawn(async move { serve(listener, state).await.unwrap() });
    addr
}

/// 带 Cloud 登录态的 server,用于验证握手回带 cloud_server_id。
pub async fn spawn_server_with_cloud(
    cloud: gateterm_server::cloud::creds::SharedCreds,
    token: &str,
) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = AppState {
        manager: SessionManager::new(1 << 20, WindowSize::default()),
        token: token.into(),
        launchers: std::sync::Arc::new(gateterm_server::launcher::providers(&Vec::new())),
        listen_port: addr.port(),
        agents: Default::default(),
        agent_sessions: std::sync::Arc::new(gateterm_server::agent::store::AgentSessionStore::new()),
        cloud,
        web_title: Default::default(),
        mcp: Default::default(),
        files: Default::default(),
        preview_tickets: std::sync::Arc::new(
            gateterm_server::files::tickets::PreviewTicketStore::new(),
        ),
    };
    tokio::spawn(async move { serve(listener, state).await.unwrap() });
    addr
}

/// 带自定义 `SharedWebTitle` 的 server,用于测试页面标题注入与热更新。
pub async fn start_test_server_with_web_title(
    web_title: gateterm_server::config::SharedWebTitle,
) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = AppState {
        manager: SessionManager::new(1 << 20, WindowSize::default()),
        token: "t".into(),
        launchers: std::sync::Arc::new(gateterm_server::launcher::providers(&Vec::new())),
        listen_port: addr.port(),
        agents: Default::default(),
        agent_sessions: std::sync::Arc::new(gateterm_server::agent::store::AgentSessionStore::new()),
        cloud: Default::default(),
        web_title,
        mcp: Default::default(),
        files: Default::default(),
        preview_tickets: std::sync::Arc::new(
            gateterm_server::files::tickets::PreviewTicketStore::new(),
        ),
    };
    tokio::spawn(async move { serve(listener, state).await.unwrap() });
    addr
}

/// 带自定义 `[mcp]` 配置的 server,用于测试 `/api/mcp/status` 与 `/mcp` 端点。
pub async fn start_test_server_with_mcp(
    token: &str,
    mcp: gateterm_server::config::McpConfig,
) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = AppState {
        manager: SessionManager::new(1 << 20, WindowSize::default()),
        token: token.into(),
        launchers: std::sync::Arc::new(gateterm_server::launcher::providers(&Vec::new())),
        listen_port: addr.port(),
        agents: Default::default(),
        agent_sessions: std::sync::Arc::new(gateterm_server::agent::store::AgentSessionStore::new()),
        cloud: Default::default(),
        web_title: Default::default(),
        mcp,
        files: Default::default(),
        preview_tickets: std::sync::Arc::new(
            gateterm_server::files::tickets::PreviewTicketStore::new(),
        ),
    };
    tokio::spawn(async move { serve(listener, state).await.unwrap() });
    addr
}

/// 带自定义 `[files]` 配置的 server,用于测试 `/api/files/*` 与 `/preview/{ticket}/*` 端点。
pub async fn start_test_server_with_files(
    token: &str,
    files: gateterm_server::config::FilesConfig,
) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = AppState {
        manager: SessionManager::new(1 << 20, WindowSize::default()),
        token: token.into(),
        launchers: std::sync::Arc::new(gateterm_server::launcher::providers(&Vec::new())),
        listen_port: addr.port(),
        agents: Default::default(),
        agent_sessions: std::sync::Arc::new(gateterm_server::agent::store::AgentSessionStore::new()),
        cloud: Default::default(),
        web_title: Default::default(),
        mcp: Default::default(),
        files,
        preview_tickets: std::sync::Arc::new(
            gateterm_server::files::tickets::PreviewTicketStore::new(),
        ),
    };
    tokio::spawn(async move { serve(listener, state).await.unwrap() });
    addr
}

/// 连上指定地址、发 hello、读回第一条控制消息并解析为 `ServerMsg`。
/// 不像 `connect()` 那样循环跳过非 HelloOk 的消息 —— 调用方关心的就是握手回的第一条。
pub async fn hello_and_first_control(addr: std::net::SocketAddr, token: &str) -> ServerMsg {
    let url = format!("ws://{addr}/ws");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    ws.send(control(&ClientMsg::Hello { token: token.into(), proto: PROTO_VERSION })).await.unwrap();
    let (_, msg) = parse_server(ws.next().await.unwrap().unwrap()).unwrap();
    msg.unwrap()
}

pub fn control(msg: &ClientMsg) -> Message {
    Message::Binary(Frame::new(CONTROL_CHANNEL, serde_json::to_vec(msg).unwrap()).encode().into())
}

pub fn parse_server(msg: Message) -> Option<(u32, Result<ServerMsg, Vec<u8>>)> {
    let Message::Binary(data) = msg else { return None };
    let frame = Frame::decode(&data).unwrap();
    if frame.channel == CONTROL_CHANNEL {
        Some((frame.channel, Ok(serde_json::from_slice(&frame.payload).unwrap())))
    } else {
        Some((frame.channel, Err(frame.payload)))
    }
}

pub type Ws = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
>;

/// 连上并完成握手,返回已认证的连接。
pub async fn connect(url: &str) -> Ws {
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    ws.send(control(&ClientMsg::Hello { token: "t".into(), proto: PROTO_VERSION })).await.unwrap();
    loop {
        if let Some((0, Ok(ServerMsg::HelloOk { .. }))) =
            parse_server(ws.next().await.unwrap().unwrap())
        {
            break;
        }
    }
    ws
}

/// 取下一条控制消息(跳过数据帧)。
pub async fn next_control(ws: &mut Ws) -> ServerMsg {
    loop {
        if let Some((0, Ok(m))) = parse_server(ws.next().await.unwrap().unwrap()) {
            return m;
        }
    }
}

pub async fn create_session(ws: &mut Ws, command: Option<Vec<String>>) -> u64 {
    ws.send(control(&ClientMsg::NewSession { name: None, command, cwd: None })).await.unwrap();
    match next_control(ws).await {
        ServerMsg::SessionEvent { session, .. } => session.id,
        other => panic!("unexpected: {other:?}"),
    }
}

/// 一个不会自己退出的会话,测完由 kill-session 收尾。
pub fn long_lived_cmd() -> Option<Vec<String>> {
    #[cfg(unix)]
    return Some(vec!["/bin/sh".into(), "-i".into()]);
    #[cfg(windows)]
    {
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        Some(vec![
            format!(r"{system_root}\System32\WindowsPowerShell\v1.0\powershell.exe"),
            "-NoLogo".into(),
            "-NoProfile".into(),
        ])
    }
}

pub fn input_frame(channel: u32, bytes: &[u8]) -> Message {
    Message::Binary(Frame::new(channel, bytes.to_vec()).encode().into())
}

/// 收集 channel 上的原始字节,直到出现 needle 或超时。
pub async fn read_channel_until(ws: &mut Ws, channel: u32, needle: &str) -> String {
    let mut acc = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        let timeout = std::time::Duration::from_millis(500);
        let Ok(Some(Ok(msg))) = tokio::time::timeout(timeout, ws.next()).await else {
            continue;
        };
        if let Some((ch, Err(bytes))) = parse_server(msg)
            && ch == channel
        {
            acc.extend_from_slice(&bytes);
            if String::from_utf8_lossy(&acc).contains(needle) {
                break;
            }
        }
    }
    String::from_utf8_lossy(&acc).into_owned()
}
