mod common;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use common::{Ws, connect, control, parse_server};
use futures_util::{SinkExt, StreamExt};
use gateterm_cloud_client::credentials::{self, Credentials};
use gateterm_protocol::{AgentState, ClientMsg, ServerMsg};
use gateterm_server::agent::store::{AgentSessionStore, hook_token, osc7501_agent_session_id};
use gateterm_server::app::{AppState, serve};
use gateterm_server::cloud::creds::SharedCreds;
use gateterm_server::cloud::notifier;
use gateterm_server::config::{AgentsConfig, WindowSize};
use gateterm_server::session::manager::SessionManager;
use gateterm_server::session::persist::{SavedSession, collect_snapshot};
use gateterm_server::session::pty::Session;
use serde_json::{Value, json};

type Seen = Arc<Mutex<Vec<Value>>>;

async fn fake_cloud() -> (String, Seen) {
    let seen: Seen = Arc::default();
    let app = Router::new()
        .route(
            "/v1/notify",
            post(
                move |State(seen): State<Seen>, axum::Json(body): axum::Json<Value>| async move {
                    seen.lock().unwrap().push(body);
                    (StatusCode::ACCEPTED, axum::Json(json!({"delivered": 1})))
                },
            ),
        )
        .with_state(seen.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, seen)
}

struct E2eHarness {
    addr: SocketAddr,
    ws_url: String,
    manager: Arc<SessionManager>,
    store: Arc<AgentSessionStore>,
    cloud_seen: Seen,
    tmp: tempfile::TempDir,
    server: tokio::task::JoinHandle<()>,
}

impl E2eHarness {
    async fn start() -> Self {
        Self::start_with_agents(AgentsConfig::default()).await
    }

    async fn start_with_agents(agents: AgentsConfig) -> Self {
        let (cloud_url, cloud_seen) = fake_cloud().await;
        let tmp = tempfile::tempdir().unwrap();
        let creds_path = tmp.path().join("cloud.json");
        credentials::save(
            &creds_path,
            &Credentials {
                url: cloud_url,
                email: "test@example.com".into(),
                token: "oct_test".into(),
                server_id: Some("srv-e2e".into()),
            },
        )
        .unwrap();

        let manager = SessionManager::new(1 << 20, WindowSize::default());
        let store = Arc::new(AgentSessionStore::new());
        let shared_creds = SharedCreds::new(Some(creds_path));
        notifier::spawn(manager.clone(), store.clone(), shared_creds.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = AppState {
            manager: manager.clone(),
            token: "t".into(),
            launchers: Arc::new(vec![]),
            listen_port: addr.port(),
            agents,
            agent_sessions: store.clone(),
            cloud: shared_creds,
            web_title: Default::default(),
            mcp: Default::default(),
            files: Default::default(),
            preview_tickets: Arc::new(gateterm_server::files::tickets::PreviewTicketStore::new()),
        };
        let server = tokio::spawn(async move { serve(listener, state).await.unwrap() });
        let ws_url = format!("ws://{addr}/ws");
        Self {
            addr,
            ws_url,
            manager,
            store,
            cloud_seen,
            tmp,
            server,
        }
    }

    fn kill_all(&self) {
        for info in self.manager.list() {
            self.manager.kill(info.id);
        }
    }
}

impl Drop for E2eHarness {
    fn drop(&mut self) {
        self.kill_all();
        self.server.abort();
    }
}

/// Cross-platform child process that prints `READY` then emits `\x1b]7501;<payload>\x07`
/// whenever a line containing `OSC:<payload>` is written to its PTY stdin.
fn osc7501_emitter_cmd() -> Option<Vec<String>> {
    #[cfg(unix)]
    return Some(vec![
        "/bin/sh".into(),
        "-c".into(),
        r#"stty -echo; printf 'READY\n'; while IFS= read -r line; do case "$line" in *OSC:*) p=$(printf '%s' "${line##*OSC:}" | tr -d '\r'); printf '\033]7501;%s\007' "$p";; esac; done"#
            .into(),
    ]);
    #[cfg(windows)]
    {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        Some(vec![
            format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe"),
            "-NoProfile".into(),
            "-NoLogo".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            "[Console]::Out.WriteLine('READY'); [Console]::Out.Flush(); \
             while (($line = [Console]::In.ReadLine()) -ne $null) { \
               $idx = $line.LastIndexOf('OSC:'); \
               if ($idx -ge 0) { \
                 $p = $line.Substring($idx + 4).Trim(); \
                 [Console]::Out.Write(([string][char]27) + ']7501;' + $p + [char]7); \
                 [Console]::Out.Flush(); \
               } }"
                .into(),
        ])
    }
}

async fn spawn_osc7501_session(manager: &Arc<SessionManager>) -> Arc<Session> {
    let session = manager.create(None, osc7501_emitter_cmd(), None).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if session.plain_text_screen(0).text.contains("READY") {
            return session;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for READY prompt; screen={:?}",
            session.plain_text_screen(0).text
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn emit_osc7501(session: &Session, payload: &str) {
    session
        .write_input(format!("OSC:{payload}\r").as_bytes())
        .unwrap();
}

async fn wait_for_agent_event<F>(ws: &mut Ws, timeout: Duration, mut pred: F) -> ServerMsg
where
    F: FnMut(&ServerMsg) -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    let mut seen = Vec::new();
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining.min(Duration::from_millis(250)), ws.next()).await {
            Ok(Some(Ok(msg))) => {
                if let Some((0, Ok(server_msg))) = parse_server(msg) {
                    if pred(&server_msg) {
                        return server_msg;
                    }
                    if matches!(server_msg, ServerMsg::AgentEvent { .. }) {
                        seen.push(server_msg);
                    }
                }
            }
            Ok(Some(Err(e))) => panic!("ws read error: {e}"),
            Ok(None) => panic!("ws closed unexpectedly; saw={seen:?}"),
            Err(_) => {}
        }
    }
    panic!("timed out waiting for matching AgentEvent; saw={seen:?}");
}

async fn collect_agent_events_for(ws: &mut Ws, duration: Duration) -> Vec<ServerMsg> {
    let deadline = tokio::time::Instant::now() + duration;
    let mut events = Vec::new();
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining.min(Duration::from_millis(50)), ws.next()).await {
            Ok(Some(Ok(msg))) => {
                if let Some((0, Ok(server_msg @ ServerMsg::AgentEvent { .. }))) = parse_server(msg)
                {
                    events.push(server_msg);
                }
            }
            Ok(Some(Err(e))) => panic!("ws read error: {e}"),
            Ok(None) => break,
            Err(_) => {}
        }
    }
    events
}

async fn wait_for_cloud_count(seen: &Seen, n: usize) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if seen.lock().unwrap().len() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!(
        "timed out waiting for {n} cloud pushes, got {}: {:?}",
        seen.lock().unwrap().len(),
        *seen.lock().unwrap()
    );
}

async fn post_hook(
    client: &reqwest::Client,
    addr: SocketAddr,
    agent: &str,
    event_slug: &str,
    session_id: u64,
    body: Value,
) -> reqwest::Response {
    client
        .post(format!("http://{addr}/hook/{agent}/{event_slug}"))
        .bearer_auth(hook_token())
        .header("X-Gateterm-Session", session_id.to_string())
        .json(&body)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn e2e_osc7501_streams_to_ws_http_and_cloud_push() {
    let h = E2eHarness::start().await;
    let mut ws = connect(&h.ws_url).await;

    let s1 = spawn_osc7501_session(&h.manager).await;
    let s2 = spawn_osc7501_session(&h.manager).await;
    let id1 = s1.id;
    let id2 = s2.id;
    let syn1 = osc7501_agent_session_id(id1);
    let syn2 = osc7501_agent_session_id(id2);

    // 1. working:progress=30 on both sessions
    emit_osc7501(&s1, "state=working:app=cargo:progress=30");
    let ev1 = wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(sid),
                state: AgentState::Working,
                progress: Some(30),
                unread_done: false,
                ..
            } if agent_id == "cargo" && agent_session_id == &syn1 && *sid == id1
        )
    })
    .await;
    assert!(matches!(ev1, ServerMsg::AgentEvent { .. }));

    emit_osc7501(&s2, "state=working:app=cargo:progress=30");
    wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(sid),
                state: AgentState::Working,
                progress: Some(30),
                unread_done: false,
                ..
            } if agent_id == "cargo" && agent_session_id == &syn2 && *sid == id2
        )
    })
    .await;

    // 2. blocked:kind=permission on both sessions
    emit_osc7501(&s1, "state=blocked:app=cargo:kind=permission");
    wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(sid),
                state: AgentState::Waiting,
                ..
            } if agent_id == "cargo" && agent_session_id == &syn1 && *sid == id1
        )
    })
    .await;

    emit_osc7501(&s2, "state=blocked:app=cargo:kind=permission");
    wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(sid),
                state: AgentState::Waiting,
                ..
            } if agent_id == "cargo" && agent_session_id == &syn2 && *sid == id2
        )
    })
    .await;

    // 3. done on both unattached sessions -> Idle with unread_done: true
    emit_osc7501(&s1, "state=done:app=cargo");
    wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(sid),
                state: AgentState::Idle,
                unread_done: true,
                progress: None,
                ..
            } if agent_id == "cargo" && agent_session_id == &syn1 && *sid == id1
        )
    })
    .await;

    emit_osc7501(&s2, "state=done:app=cargo");
    wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(sid),
                state: AgentState::Idle,
                unread_done: true,
                progress: None,
                ..
            } if agent_id == "cargo" && agent_session_id == &syn2 && *sid == id2
        )
    })
    .await;

    // 4. GET /api/agents/sessions returns both via list_visible()
    let client = reqwest::Client::new();
    let resp: Value = client
        .get(format!("http://{}/api/agents/sessions", h.addr))
        .bearer_auth("t")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let agent_sessions = resp["sessions"].as_array().unwrap();
    assert_eq!(agent_sessions.len(), 2, "got {agent_sessions:?}");
    let ids: Vec<&str> = agent_sessions
        .iter()
        .map(|s| s["agent_session_id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&syn1.as_str()), "missing {syn1}: {ids:?}");
    assert!(ids.contains(&syn2.as_str()), "missing {syn2}: {ids:?}");
    assert!(agent_sessions.iter().all(|s| s["unread_done"] == json!(true)));

    // 5. GET /api/sessions (MCP/REST list_sessions) also sees both via list_visible()
    let mcp_resp: Value = client
        .get(format!("http://{}/api/sessions", h.addr))
        .bearer_auth("t")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rest_sessions = mcp_resp["sessions"].as_array().unwrap();
    assert_eq!(rest_sessions.len(), 2, "got {rest_sessions:?}");
    for item in rest_sessions {
        assert_eq!(item["agent"]["agent_id"], json!("cargo"), "{item:?}");
        assert_eq!(item["agent"]["state"], json!("idle"), "{item:?}");
    }

    // 6. Cloud receives waiting -> resolved -> done independently per terminal
    wait_for_cloud_count(&h.cloud_seen, 6).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let pushes = h.cloud_seen.lock().unwrap().clone();
    assert_eq!(pushes.len(), 6, "unexpected extra cloud pushes: {pushes:?}");
    let kinds_for = |sid: u64| -> Vec<String> {
        pushes
            .iter()
            .filter(|p| p["session"] == json!(sid))
            .map(|p| {
                assert_eq!(p["agent_id"], json!("cargo"), "{p:?}");
                p["kind"].as_str().unwrap().to_string()
            })
            .collect()
    };
    assert_eq!(kinds_for(id1), vec!["waiting", "resolved", "done"]);
    assert_eq!(kinds_for(id2), vec!["waiting", "resolved", "done"]);

    // 7. Isolation: store.list() remains Hook-only and persist saves them as Terminal (never Agent)
    assert!(h.store.list().is_empty(), "store.list() must remain Hook-only");
    let snapshot = collect_snapshot(&h.manager, &h.store, h.tmp.path());
    assert_eq!(snapshot.sessions.len(), 2);
    for saved in &snapshot.sessions {
        assert!(
            matches!(saved, SavedSession::Terminal { .. }),
            "OSC 7501 session must be persisted as SavedSession::Terminal, got {saved:?}"
        );
    }
}

#[tokio::test]
async fn hook_stop_sets_unread_done_in_single_event_and_clears_on_attach() {
    let h = E2eHarness::start().await;
    let mut ws = connect(&h.ws_url).await;
    let session = h.manager.create(None, common::long_lived_cmd(), None).unwrap();
    let sid = session.id;
    let client = reqwest::Client::new();
    let body = json!({"session_id": "hook-s1", "stop_hook_active": false});

    // 1. Unattached session receives UserPromptSubmit
    let r1 = post_hook(&client, h.addr, "claude-code", "user-prompt-submit", sid, body.clone()).await;
    assert!(r1.status().is_success());
    wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(s),
                state: AgentState::Thinking,
                unread_done: false,
                ..
            } if agent_id == "claude-code" && agent_session_id == "hook-s1" && *s == sid
        )
    })
    .await;

    // 2. Unattached Stop -> verify EXACTLY ONE AgentEvent arrives with Idle + unread_done: true
    let r2 = post_hook(&client, h.addr, "claude-code", "stop", sid, body.clone()).await;
    assert!(r2.status().is_success());
    let first = wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                ..
            } if agent_id == "claude-code" && agent_session_id == "hook-s1"
        )
    })
    .await;
    assert!(
        matches!(
            first,
            ServerMsg::AgentEvent {
                state: AgentState::Idle,
                unread_done: true,
                ..
            }
        ),
        "expected single Stop AgentEvent with Idle + unread_done: true, got {first:?}"
    );
    let extra = collect_agent_events_for(&mut ws, Duration::from_millis(200)).await;
    assert!(
        extra.is_empty(),
        "Stop must emit a single AgentEvent without a follow-up update, got extra={extra:?}"
    );

    // 3. WS sends ClientMsg::Attach -> AgentEvent arrives clearing unread_done to false
    ws.send(control(&ClientMsg::Attach {
        id: sid,
        channel: 1,
        last_seq: None,
        cols: 80,
        rows: 24,
        colors: None,
    }))
    .await
    .unwrap();
    wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(s),
                state: AgentState::Idle,
                unread_done: false,
                ..
            } if agent_id == "claude-code" && agent_session_id == "hook-s1" && *s == sid
        )
    })
    .await;

    // 4. Subsequent Stop while attached -> unread_done stays false
    let r3 = post_hook(&client, h.addr, "claude-code", "user-prompt-submit", sid, body.clone()).await;
    assert!(r3.status().is_success());
    wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                state: AgentState::Thinking,
                ..
            } if agent_id == "claude-code" && agent_session_id == "hook-s1"
        )
    })
    .await;

    let r4 = post_hook(&client, h.addr, "claude-code", "stop", sid, body).await;
    assert!(r4.status().is_success());
    let stop_attached = wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                ..
            } if agent_id == "claude-code" && agent_session_id == "hook-s1"
        )
    })
    .await;
    assert!(
        matches!(
            stop_attached,
            ServerMsg::AgentEvent {
                state: AgentState::Idle,
                unread_done: false,
                ..
            }
        ),
        "expected Stop while attached to have unread_done: false, got {stop_attached:?}"
    );
}

#[tokio::test]
async fn e2e_hook_takeover_withdraws_osc7501_without_duplicate_push() {
    let h = E2eHarness::start().await;
    let mut ws = connect(&h.ws_url).await;
    let session = spawn_osc7501_session(&h.manager).await;
    let sid = session.id;
    let syn_id = osc7501_agent_session_id(sid);
    let client = reqwest::Client::new();

    // 1. Session emits OSC 7501 app=claude working -> normalized to claude-code / osc7501-{sid}
    emit_osc7501(&session, "state=working:app=claude");
    wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(s),
                state: AgentState::Working,
                ..
            } if agent_id == "claude-code" && agent_session_id == &syn_id && *s == sid
        )
    })
    .await;

    // 2. Hook claude-code SessionStart withdraws osc7501-{sid} (Done) and publishes Hook session
    let body = json!({"session_id": "takeover-1", "stop_hook_active": false});
    let r1 = post_hook(&client, h.addr, "claude-code", "session-start", sid, body.clone()).await;
    assert!(r1.status().is_success());
    wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(s),
                state: AgentState::Done,
                ..
            } if agent_id == "claude-code" && agent_session_id == &syn_id && *s == sid
        )
    })
    .await;
    wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(s),
                state: AgentState::Idle,
                ..
            } if agent_id == "claude-code" && agent_session_id == "takeover-1" && *s == sid
        )
    })
    .await;

    // 3. Suppressed OSC 7501 done produces ZERO Cloud push and zero WS osc7501 event
    emit_osc7501(&session, "state=done:app=claude");
    let suppressed_ws = collect_agent_events_for(&mut ws, Duration::from_millis(300)).await;
    assert!(
        suppressed_ws.is_empty(),
        "suppressed 7501 done must not emit WS events: {suppressed_ws:?}"
    );
    assert!(
        h.cloud_seen.lock().unwrap().is_empty(),
        "suppressed 7501 done must produce zero Cloud push: {:?}",
        *h.cloud_seen.lock().unwrap()
    );

    // 4. Hook UserPromptSubmit -> Stop produces EXACTLY ONE Cloud done push
    let r2 = post_hook(&client, h.addr, "claude-code", "user-prompt-submit", sid, body.clone()).await;
    assert!(r2.status().is_success());
    let r3 = post_hook(&client, h.addr, "claude-code", "stop", sid, body.clone()).await;
    assert!(r3.status().is_success());
    wait_for_cloud_count(&h.cloud_seen, 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        *h.cloud_seen.lock().unwrap(),
        vec![json!({"session": sid, "agent_id": "claude-code", "kind": "done"})]
    );

    // 5. Hook SessionEnd leaves no ghost osc7501-{sid}
    let r4 = post_hook(&client, h.addr, "claude-code", "session-end", sid, body).await;
    assert!(r4.status().is_success());
    wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                state: AgentState::Done,
                ..
            } if agent_id == "claude-code" && agent_session_id == "takeover-1"
        )
    })
    .await;
    let ghost_events = collect_agent_events_for(&mut ws, Duration::from_millis(200)).await;
    assert!(
        !ghost_events.iter().any(|m| matches!(
            m,
            ServerMsg::AgentEvent { agent_session_id, .. } if agent_session_id == &syn_id
        )),
        "SessionEnd must not resurrect ghost osc7501 session: {ghost_events:?}"
    );
    let visible: Value = client
        .get(format!("http://{}/api/agents/sessions", h.addr))
        .bearer_auth("t")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !visible["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["agent_session_id"] == json!(syn_id)),
        "GET /api/agents/sessions must not contain ghost {syn_id}: {visible:?}"
    );
}

#[tokio::test]
async fn e2e_session_kill_clears_osc7501_immediately() {
    let h = E2eHarness::start().await;
    let mut ws = connect(&h.ws_url).await;
    // Hot-rebind idempotency: repeated start_program_status_bridge calls must not spawn duplicates.
    h.store.start_program_status_bridge(h.manager.clone());
    let session = spawn_osc7501_session(&h.manager).await;
    let sid = session.id;
    let syn_id = osc7501_agent_session_id(sid);

    emit_osc7501(&session, "state=working:app=cargo");
    wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(s),
                state: AgentState::Working,
                ..
            } if agent_id == "cargo" && agent_session_id == &syn_id && *s == sid
        )
    })
    .await;
    let dup_working = collect_agent_events_for(&mut ws, Duration::from_millis(150)).await;
    assert!(
        dup_working.is_empty(),
        "hot-rebind bridge must not duplicate Working events: {dup_working:?}"
    );

    let started = Instant::now();
    assert!(h.manager.kill(sid));
    wait_for_agent_event(&mut ws, Duration::from_secs(2), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                session: Some(s),
                state: AgentState::Done,
                ..
            } if agent_id == "cargo" && agent_session_id == &syn_id && *s == sid
        )
    })
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "withdrawal on kill must be immediate (not waiting for 10s sweeper), took {:?}",
        started.elapsed()
    );

    let client = reqwest::Client::new();
    let visible: Value = client
        .get(format!("http://{}/api/agents/sessions", h.addr))
        .bearer_auth("t")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        visible["sessions"].as_array().unwrap().is_empty(),
        "killed session must not linger in GET /api/agents/sessions: {visible:?}"
    );
}

#[tokio::test]
async fn e2e_blocking_hook_first_after_osc7501_withdraws_synthetic_badge() {
    let mut agents = AgentsConfig::default();
    agents.pending_timeout_secs = 2;
    let h = E2eHarness::start_with_agents(agents).await;
    let mut ws = connect(&h.ws_url).await;
    let session = spawn_osc7501_session(&h.manager).await;
    let sid = session.id;
    let syn_id = osc7501_agent_session_id(sid);

    emit_osc7501(&session, "state=working:app=claude");
    wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                state: AgentState::Working,
                ..
            } if agent_id == "claude-code" && agent_session_id == &syn_id
        )
    })
    .await;

    // PermissionRequest is the VERY FIRST hook event after OSC 7501
    let client = reqwest::Client::new();
    let addr = h.addr;
    let hook_task = tokio::spawn(async move {
        let resp = post_hook(
            &client,
            addr,
            "claude-code",
            "permission-request",
            sid,
            json!({
                "session_id": "perm-first-1",
                "tool_name": "Bash",
                "tool_input": {"command": "echo hi"}
            }),
        )
        .await;
        assert!(resp.status().is_success());
    });

    // Must withdraw osc7501-{sid} (Done) before or alongside Waiting with pending
    wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                state: AgentState::Done,
                ..
            } if agent_id == "claude-code" && agent_session_id == &syn_id
        )
    })
    .await;
    let waiting = wait_for_agent_event(&mut ws, Duration::from_secs(5), |m| {
        matches!(
            m,
            ServerMsg::AgentEvent {
                agent_id,
                agent_session_id,
                state: AgentState::Waiting,
                pending: Some(_),
                ..
            } if agent_id == "claude-code" && agent_session_id == "perm-first-1"
        )
    })
    .await;
    let pending_id = match waiting {
        ServerMsg::AgentEvent { pending: Some(id), .. } => id,
        other => unreachable!("{other:?}"),
    };

    // GET /api/agents/sessions must show only the Hook session, never a lingering osc7501 badge
    let http = reqwest::Client::new();
    let visible: Value = http
        .get(format!("http://{}/api/agents/sessions", h.addr))
        .bearer_auth("t")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let list = visible["sessions"].as_array().unwrap();
    assert_eq!(list.len(), 1, "expected only Hook session, got {list:?}");
    assert_eq!(list[0]["agent_session_id"], json!("perm-first-1"));

    // Cleanly answer the pending request so the hook task completes promptly
    let ans = http
        .post(format!("http://{}/api/agents/answer", h.addr))
        .bearer_auth("t")
        .json(&json!({"pending_id": pending_id, "decision": "allow"}))
        .send()
        .await
        .unwrap();
    assert!(ans.status().is_success());
    hook_task.await.unwrap();
}
