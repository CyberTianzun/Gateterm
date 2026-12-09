//! Codex adapter。与 Claude Code 的差异都在这里被钉死。

mod common;

use gateterm_server::agent::detect::DetectEnv;
use gateterm_server::agent::edit::{apply_to_json, is_ours, InstallCtx};
use gateterm_server::agent::{find, store::hook_token, Confidence};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

const PORT: u16 = 7683;

fn ctx(home: &Path) -> InstallCtx {
    InstallCtx { home: home.to_path_buf(), port: PORT, include_blocking: true }
}

fn installed(home: &Path, base: Value) -> Value {
    let mut doc = base;
    for e in find("codex").unwrap().plan_install(&ctx(home)).unwrap() {
        apply_to_json(&mut doc, &e.op).unwrap();
    }
    doc
}

fn uninstalled(home: &Path, base: Value) -> Value {
    let mut doc = base;
    for e in find("codex").unwrap().plan_uninstall(&ctx(home)).unwrap() {
        apply_to_json(&mut doc, &e.op).unwrap();
    }
    doc
}

/// `~/.codex/config.toml` 是 Codex 自己写的,我们从不碰 —— 它存在就是硬证据。
/// 这一点和 Claude Code 相反:那边 `~/.claude/` 我们也会写,所以不能这么判。
#[test]
fn config_toml_is_hard_evidence() {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir(home.path().join(".codex")).unwrap();
    fs::write(home.path().join(".codex").join("config.toml"), "model = \"gpt\"").unwrap();
    let d = find("codex")
        .unwrap()
        .detect(&DetectEnv { home: home.path().into(), path: None });
    assert!(d.installed);
    assert_eq!(d.confidence, Confidence::High);
    assert_eq!(d.reason, "config-file");
}

/// 只有我们写的 hooks.json,证明不了用户装过 Codex。
#[test]
fn our_hooks_file_alone_is_not_evidence() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".codex");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("hooks.json"), "{}").unwrap();
    let d = find("codex")
        .unwrap()
        .detect(&DetectEnv { home: home.path().into(), path: None });
    assert!(!d.installed);
}

/// Codex 不支持 http 型 hook,只能 command 型;而且它接受的 group **不带 matcher**。
#[test]
fn hooks_are_command_type_without_matcher() {
    let home = tempfile::tempdir().unwrap();
    let doc = installed(home.path(), json!({}));
    let group = &doc["hooks"]["PreToolUse"][0];
    assert!(group.get("matcher").is_none(), "Codex 的 group 不该带 matcher");
    let hook = &group["hooks"][0];
    assert_eq!(hook["type"], "command");
    let cmd = hook["command"].as_str().unwrap();
    assert!(cmd.contains("hook http://127.0.0.1:7683/hook/codex/pre-tool-use"), "命令串:{cmd}");
}

#[test]
fn blocking_hook_gets_a_human_sized_timeout() {
    let home = tempfile::tempdir().unwrap();
    let doc = installed(home.path(), json!({}));
    assert_eq!(doc["hooks"]["PermissionRequest"][0]["hooks"][0]["timeout"], 600);
    assert_eq!(doc["hooks"]["Stop"][0]["hooks"][0]["timeout"], 30);
    for event in ["Interrupt", "SessionEnd"] {
        let hook = &doc["hooks"][event][0]["hooks"][0];
        assert_eq!(hook["timeout"], 3, "{event} 的超时不能超过 Codex 的上限");
        assert!(hook["command"].as_str().unwrap().contains(
            &format!("/hook/codex/{}", gateterm_server::agent::edit::slug_of_event(event))
        ));
    }
}

#[test]
fn interrupt_keeps_the_session_but_session_end_finishes_it() {
    use gateterm_protocol::AgentState;
    let adapter = find("codex").unwrap();
    assert_eq!(adapter.parse("Interrupt", &json!({})).unwrap().state, Some(AgentState::Idle));
    assert_eq!(adapter.parse("Stop", &json!({})).unwrap().state, Some(AgentState::Idle));
    assert_eq!(adapter.parse("SessionEnd", &json!({})).unwrap().state, Some(AgentState::Done));
}

#[tokio::test]
async fn ctrl_c_updates_the_http_snapshot_and_broadcasts_the_transition() {
    use gateterm_protocol::{AgentState, ServerMsg};
    let addr = common::start_test_server_at("t", 1 << 16, Default::default(), vec![]).await;
    let mut ws = common::connect(&format!("ws://{addr}/ws")).await;
    let client = reqwest::Client::new();
    for (event, expected) in [
        ("session-start", AgentState::Idle),
        ("pre-tool-use", AgentState::Working),
        ("interrupt", AgentState::Idle),
        ("user-prompt-submit", AgentState::Thinking),
        ("session-end", AgentState::Done),
    ] {
        let response = client.post(format!("http://{addr}/hook/codex/{event}"))
            .bearer_auth(hook_token())
            .header("X-Gateterm-Session", "9")
            .json(&json!({"session_id": "cx-ctrl-c"}))
            .send().await.unwrap();
        assert_eq!(response.status(), 200);
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), common::next_control(&mut ws))
            .await.unwrap();
        assert!(matches!(event, ServerMsg::AgentEvent { state, .. } if state == expected));
        let body: Value = client.get(format!("http://{addr}/api/agents/sessions"))
            .bearer_auth("t").send().await.unwrap().json().await.unwrap();
        assert_eq!(body["sessions"][0]["state"], serde_json::to_value(expected).unwrap());
    }
}

#[test]
fn install_is_idempotent_and_uninstall_restores() {
    let home = tempfile::tempdir().unwrap();
    let user = json!({"hooks":{"Stop":[{"hooks":[{"type":"command","command":"their-own.sh"}]}]}});
    let once = installed(home.path(), user.clone());
    assert_eq!(installed(home.path(), once.clone()), once, "装两次必须收敛");
    assert_eq!(uninstalled(home.path(), once), user, "卸载必须还原");
}

/// 所有权跨两种承载是同一个概念:http 型看 url,command 型看命令串里的那个 URL。
#[test]
fn ownership_spans_both_transports() {
    let http = json!({"type":"http","url":"http://127.0.0.1:7683/hook/codex/stop"});
    let cmd = json!({"type":"command","command":"\"/opt/gateterm-server\" hook http://127.0.0.1:7683/hook/codex/stop"});
    assert!(is_ours(&http, PORT));
    assert!(is_ours(&cmd, PORT));

    for bad in [
        json!({"type":"command","command":"\"/opt/gateterm-server\" hook http://127.0.0.1:9999/hook/codex/stop"}),
        json!({"type":"command","command":"node /some/other-vendor-hook.js"}),
        json!({"type":"command","command":"curl http://evil.example/hook/codex/stop"}),
    ] {
        assert!(!is_ours(&bad, PORT), "不该认领: {bad}");
    }
}

/// hook 子命令的端到端:它就是 Codex 那边实际会被执行的东西。
#[tokio::test]
async fn hook_cli_reaches_the_server() {
    let addr = common::start_test_server_at("tok", 1 << 16, Default::default(), vec![]).await;
    let url = format!("http://127.0.0.1:{}/hook/codex/pre-tool-use", addr.port());
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_gateterm-server"))
        .args(["hook", &url])
        .env("GATETERM_SESSION_ID", "9")
        .env("GATETERM_HOOK_TOKEN", hook_token())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map(|mut c| {
            let mut stdin = c.stdin.take().unwrap();
            tokio::spawn(async move {
                use tokio::io::AsyncWriteExt;
                let _ = stdin.write_all(br#"{"session_id":"cx1","tool_name":"shell"}"#).await;
            });
            c
        })
        .unwrap()
        .wait_with_output()
        .await
        .unwrap();
    assert!(out.status.success());

    let body = reqwest::Client::new()
        .get(format!("http://{addr}/api/agents/sessions"))
        .header("Authorization", "Bearer tok")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["sessions"][0]["agent_id"], "codex");
    assert_eq!(v["sessions"][0]["agent_session_id"], "cx1");
    assert_eq!(v["sessions"][0]["state"], "working");
    assert_eq!(v["sessions"][0]["detail"], "shell");
}

/// 环境里没有那两个变量就**立刻退出、不联网** —— 「只管托管会话」这条边界的执行点
/// 在客户端这一侧,而不是等服务端拒收。
#[tokio::test]
async fn hook_cli_stays_silent_without_env() {
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_gateterm-server"))
        .args(["hook", "http://127.0.0.1:1/hook/codex/stop"])
        .env_remove("GATETERM_SESSION_ID")
        .env_remove("GATETERM_HOOK_TOKEN")
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty(), "不该有任何输出 —— 输出会被 agent 当成决策");
}

/// 宿主不在时也必须安静退出:绝不能把 agent 卡住,也绝不能打印出什么被当成决策。
#[tokio::test]
async fn hook_cli_survives_a_dead_host() {
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_gateterm-server"))
        .args(["hook", "http://127.0.0.1:1/hook/codex/stop"])
        .env("GATETERM_SESSION_ID", "1")
        .env("GATETERM_HOOK_TOKEN", "whatever")
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
}

/// Codex 的常驻 `app-server --managed-daemon` 会带着首次启动它的旧终端 `GATETERM_SESSION_ID`
/// 发送后续所有会话的 hook。不得用那个早已失效的会话号覆盖当前存活终端,否则图标和聊天入口会消失。
#[tokio::test]
async fn stale_daemon_session_header_does_not_overwrite_live_terminal_session() {
    use gateterm_server::agent::store::{AgentSessionStore, Update};
    use gateterm_server::app::{serve, AppState};
    use gateterm_server::session::manager::SessionManager;
    use std::sync::Arc;

    let manager = SessionManager::new(1 << 16, Default::default());
    let terminal = manager.create(None, None, None).unwrap();
    let store = Arc::new(AgentSessionStore::new());
    store.apply(
        "codex",
        "cx-resumed",
        Some(terminal.id),
        Update {
            cwd: Some("/work/repo".into()),
            ..Default::default()
        },
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = AppState {
        manager: manager.clone(),
        token: "tok".into(),
        launchers: Arc::new(vec![]),
        listen_port: addr.port(),
        agents: Default::default(),
        agent_sessions: store.clone(),
        cloud: Default::default(),
        web_title: Default::default(),
        mcp: Default::default(),
        files: Default::default(),
        preview_tickets: Arc::new(gateterm_server::files::tickets::PreviewTicketStore::new()),
    };
    let server = tokio::spawn(async move { serve(listener, state).await.unwrap() });
    let client = reqwest::Client::new();

    for event in ["session-start", "pre-tool-use", "stop"] {
        let r = client
            .post(format!("http://{addr}/hook/codex/{event}"))
            .bearer_auth(hook_token())
            .header("X-Gateterm-Session", "29")
            .json(&json!({
                "session_id": "cx-resumed",
                "cwd": "/work/repo",
                "tool_name": "Bash",
                "transcript_path": "/tmp/rollout-cx-resumed.jsonl"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
    }

    let alive = |id: u64| manager.get(id).is_some();
    assert!(
        store.sweep(999_999, &alive, 600, 300).is_empty(),
        "绑定在存活终端上的 Codex 会话不该被清理器当成死会话扫掉"
    );

    let snap = store.snapshot("codex", "cx-resumed").unwrap();
    assert_eq!(snap.session, Some(terminal.id));
    assert_eq!(
        snap.transcript.as_deref(),
        Some("/tmp/rollout-cx-resumed.jsonl")
    );
    assert!(snap.supports_transcript);

    manager.kill(terminal.id);
    server.abort();
}

