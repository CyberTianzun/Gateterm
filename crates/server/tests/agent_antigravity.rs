//! Antigravity(agy)adapter。依据是 agy 1.3.5 内嵌的 hooks 文档,关键行为本机实测过。
//!
//! 全部用 tempfile 造假 home,不碰真实的 `~/.gemini`。

mod common;

use gateterm_server::agent::apply::{apply, ApplyError, ApplyOpts};
use gateterm_server::agent::antigravity_transcript::{locate, parse};
use gateterm_server::agent::detect::DetectEnv;
use gateterm_server::agent::edit::{InstallCtx, is_ours};
use gateterm_server::agent::store::hook_token;
use gateterm_server::agent::transcript::{Block, Role};
use gateterm_server::agent::{find, plan_purge, scan, Integration};
use gateterm_protocol::AgentState;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

const FIXTURE: &str = include_str!("fixtures/antigravity-transcript.jsonl");

struct Env {
    home: tempfile::TempDir,
    backups: tempfile::TempDir,
}

fn env() -> Env {
    Env { home: tempfile::tempdir().unwrap(), backups: tempfile::tempdir().unwrap() }
}

impl Env {
    fn hooks(&self) -> PathBuf {
        self.home.path().join(".gemini/config/hooks.json")
    }
    fn ctx(&self, port: u16) -> InstallCtx {
        InstallCtx { home: self.home.path().to_path_buf(), port, include_blocking: true }
    }
    fn opts(&self) -> ApplyOpts {
        ApplyOpts { enabled: true, backup_dir: self.backups.path().to_path_buf(), backup_keep: 5 }
    }
    fn install(&self, port: u16) -> Result<(), ApplyError> {
        apply(&find("antigravity").unwrap().plan_install(&self.ctx(port)).unwrap(), &self.opts()).map(|_| ())
    }
    fn uninstall(&self) {
        apply(&find("antigravity").unwrap().plan_uninstall(&self.ctx(0)).unwrap(), &self.opts()).unwrap();
    }
    fn integration(&self, port: u16) -> Integration {
        let env = DetectEnv { home: self.home.path().to_path_buf(), path: None };
        scan(&env, port).into_iter().find(|a| a.id == "antigravity").unwrap().integration
    }
    fn seed(&self, v: &Value) {
        fs::create_dir_all(self.hooks().parent().unwrap()).unwrap();
        fs::write(self.hooks(), serde_json::to_string_pretty(v).unwrap()).unwrap();
    }
    fn doc(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.hooks()).unwrap()).unwrap()
    }
}

/// 共用文件里只占 `gateterm` 这一个顶层键,别人的具名 hook 原样不动。
#[test]
fn installs_as_one_named_entry_in_the_shared_file() {
    let e = env();
    let theirs = json!({ "lint": { "PostToolUse": [{ "matcher": "run_command", "hooks": [{ "command": "./lint.sh" }] }] } });
    e.seed(&theirs);
    e.install(7683).unwrap();
    let doc = e.doc();
    assert_eq!(doc["lint"], theirs["lint"]);
    let ours = &doc["gateterm"];
    // 平铺事件直接是处理器列表;工具事件要包 {matcher, hooks}
    assert!(is_ours(&ours["SessionStart"][0], 7683));
    assert!(ours["Stop"][0]["command"].is_string());
    assert_eq!(ours["PostToolUse"][0]["matcher"], "*");
    assert!(is_ours(&ours["PostToolUse"][0]["hooks"][0], 7683));
}

/// 实测:PreToolUse 的回复里没有 decision 时 agy 直接拒绝工具调用;能填的 decision 又都会
/// 改掉用户自己的授权流程。所以绝不能装。
#[test]
fn never_installs_pre_tool_use() {
    let e = env();
    e.install(7683).unwrap();
    assert!(e.doc()["gateterm"].get("PreToolUse").is_none());
}

/// 同名但不是我们写的条目:拒绝覆盖,文件原样不动。
#[test]
fn foreign_entry_with_our_name_is_never_overwritten() {
    let e = env();
    let foreign = json!({ "gateterm": { "Stop": [{ "command": "./mine.sh" }] } });
    e.seed(&foreign);
    assert!(matches!(e.install(7683), Err(ApplyError::Invalid { .. })));
    assert_eq!(e.doc(), foreign);
    e.uninstall();
    assert_eq!(e.doc(), foreign, "卸载也不能删别人的同名条目");
}

#[test]
fn integration_states_and_uninstall_keeps_others() {
    let e = env();
    e.seed(&json!({ "lint": { "Stop": [{ "command": "./lint.sh" }] } }));
    assert_eq!(e.integration(7683), Integration::NotInstalled);
    e.install(7683).unwrap();
    assert_eq!(e.integration(7683), Integration::Installed);
    assert_eq!(e.integration(9999), Integration::StalePort);
    // 端口变了重装一遍就对齐,不会留两份
    e.install(9999).unwrap();
    assert_eq!(e.integration(9999), Integration::Installed);
    e.uninstall();
    assert_eq!(e.doc(), json!({ "lint": { "Stop": [{ "command": "./lint.sh" }] } }));
}

#[test]
fn purge_removes_our_entry() {
    let e = env();
    e.install(7683).unwrap();
    let a = find("antigravity").unwrap();
    apply(&plan_purge(a, &e.ctx(0)).unwrap(), &e.opts()).unwrap();
    assert!(e.doc().get("gateterm").is_none());
}

#[test]
fn uninstall_without_install_creates_nothing() {
    let e = env();
    e.uninstall();
    assert!(!e.hooks().exists());
}

/// payload 是驼峰的:会话 id 是 conversationId,每个事件都带 transcriptPath。
#[test]
fn parses_payloads() {
    let a = find("antigravity").unwrap();
    let body = json!({
        "conversationId": "c-1",
        "workspacePaths": ["/w"],
        "transcriptPath": "/t/transcript_full.jsonl",
        "toolCall": { "name": "view_file", "args": {} },
    });
    assert_eq!(a.agent_session_id(&body).as_deref(), Some("c-1"));
    let up = a.parse("PostToolUse", &body).unwrap();
    assert_eq!(up.state, Some(AgentState::Working));
    assert_eq!(up.detail.as_deref(), Some("view_file"));
    assert_eq!(up.cwd.as_deref(), Some("/w"));
    assert_eq!(up.transcript.as_deref(), Some("/t/transcript_full.jsonl"));
    assert_eq!(a.parse("PreInvocation", &body).unwrap().state, Some(AgentState::Thinking));
    assert_eq!(a.parse("Stop", &body).unwrap().state, Some(AgentState::Idle));
    assert!(a.parse("PostInvocation", &body).is_none());
}

#[test]
fn gemini_cli_hook_payload_is_not_an_antigravity_session() {
    let a = find("antigravity").unwrap();
    let body = json!({"session_id":"gemini-session", "cwd":"/w", "transcript_path":"/tmp/gemini.json"});
    assert!(a.agent_session_id(&body).is_none());
    assert!(a.parse("SessionStart", &body).is_none());
    assert!(a.parse("PreInvocation", &body).is_none());
}

#[test]
fn tool_errors_are_reported_and_next_invocation_clears_error() {
    let a = find("antigravity").unwrap();
    let body = json!({"conversationId":"c-1", "toolCall":{"name":"run_command"}, "error":"exit status 1"});
    let update = a.parse("PostToolUse", &body).unwrap();
    assert_eq!(update.state, Some(AgentState::Error));
    assert_eq!(update.detail.as_deref(), Some("run_command"));
    assert_eq!(a.parse("PreInvocation", &body).unwrap().state, Some(AgentState::Thinking));
}

#[test]
fn gemini_cli_and_antigravity_ide_files_do_not_identify_antigravity_cli() {
    let e = env();
    fs::create_dir_all(e.home.path().join(".gemini/antigravity/brain")).unwrap();
    fs::write(e.home.path().join(".gemini/settings.json"), r#"{"model":"gemini"}"#).unwrap();
    let env = DetectEnv { home: e.home.path().to_path_buf(), path: None };
    let a = find("antigravity").unwrap();
    assert_eq!(a.name(), "Antigravity CLI");
    assert!(!a.detect(&env).installed);
    fs::create_dir_all(e.home.path().join(".gemini/antigravity-cli")).unwrap();
    fs::write(e.home.path().join(".gemini/antigravity-cli/installation_id"), "test").unwrap();
    assert!(a.detect(&env).installed);
}

#[cfg(windows)]
#[test]
fn replaces_legacy_quoted_commands_and_recognizes_the_encoded_install() {
    let e = env();
    e.seed(&json!({"gateterm":{"Stop":[{"type":"command", "command":
        "\"C:\\Old Gateterm\\gateterm-desktop.exe\" hook http://127.0.0.1:7683/hook/antigravity/stop"}]}}));
    assert_eq!(e.integration(7683), Integration::Outdated);
    e.install(7683).unwrap();
    assert_eq!(e.integration(7683), Integration::Installed);
    assert_eq!(e.integration(9999), Integration::StalePort);
    e.uninstall();
    assert!(e.doc().get("gateterm").is_none());
}

#[test]
fn newer_transcript_includes_thinking_and_skips_unfinished_tool_results() {
    let text = concat!(
        "{\"step_index\":0,\"type\":\"PLANNER_RESPONSE\",\"thinking\":\"Inspect the file first.\",\"tool_calls\":[{\"name\":\"read_file\",\"args\":{\"path\":\"README.md\"}}]}\n",
        "{\"step_index\":1,\"type\":\"GENERIC\",\"status\":\"RUNNING\",\"content\":\"Still running\"}\n",
        "{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"thinking\":\"Consider the result.\",\"content\":\"Done.\"}\n"
    );
    let messages = parse(text, 0);
    assert_eq!(messages.len(), 2);
    assert!(matches!(&messages[0].blocks[0], Block::Thinking { text } if text == "Inspect the file first."));
    assert!(matches!(&messages[0].blocks[1], Block::ToolUse { name, input } if name == "read_file" && input == "README.md"));
    assert!(matches!(&messages[1].blocks[1], Block::Text { text } if text == "Done."));
    assert_eq!(messages[1].id, "step-2");
}

#[test]
fn transcript_locator_accepts_the_documented_filename_without_full_log() {
    let e = env();
    let logs = e.home.path().join(".gemini/antigravity-cli/brain/c-1/.system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(logs.join("transcript.jsonl"), "").unwrap();
    assert_eq!(locate(e.home.path(), "c-1"), Some(logs.join("transcript.jsonl")));
    fs::write(logs.join("transcript_full.jsonl"), "").unwrap();
    assert_eq!(locate(e.home.path(), "c-1"), Some(logs.join("transcript_full.jsonl")));
}

/// agy 要求每个 hook 都在 stdout 输出 JSON 对象:状态事件经路由回 `{}`,不是空 body。
#[tokio::test]
async fn hook_route_replies_with_an_empty_json_object() {
    let addr = common::start_test_server_at("tok", 1 << 16, Default::default(), vec![]).await;
    let r = reqwest::Client::new()
        .post(format!("http://{addr}/hook/antigravity/pre-invocation"))
        .header("Authorization", format!("Bearer {}", hook_token()))
        .header("X-Gateterm-Session", "4")
        .body(json!({ "conversationId": "c-9", "workspacePaths": ["/w"] }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.text().await.unwrap(), "{}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn installed_hooks_link_terminal_state_and_chat_messages() {
    use std::io::Write;
    use std::process::Stdio;
    let e = env();
    let transcript = e.home.path().join("transcript.jsonl");
    fs::write(&transcript, format!("{FIXTURE}\n{}\n", json!({
        "step_index": 5, "type": "PLANNER_RESPONSE", "thinking": "Review the result."
    }))).unwrap();
    let addr = common::start_test_server_at("tok", 1 << 16, Default::default(), vec![]).await;
    let client = reqwest::Client::new();
    // Ensure the spawned axum server task is actively serving before firing external hook processes.
    let init: Value = client.get(format!("http://{addr}/api/agents/sessions"))
        .bearer_auth("tok").send().await.unwrap().json().await.unwrap();
    assert_eq!(init["sessions"], json!([]));
    let body = json!({
        "conversationId": "agy-live", "workspacePaths": [e.home.path()],
        "transcriptPath": transcript, "toolCall": {"name": "view_file", "args": {}}
    });
    for (event, expected) in [("SessionStart", "idle"), ("PreInvocation", "thinking"),
        ("PostToolUse", "working"), ("Stop", "idle")] {
        let command = gateterm_server::agent::hook_cli::command_for_executable(
            "antigravity", addr.port(), event, std::path::Path::new(env!("CARGO_BIN_EXE_gateterm-server")));
        let payload = body.to_string();
        let token = hook_token().to_string();
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            tokio::task::spawn_blocking(move || {
                let mut shell = if cfg!(windows) {
                    let mut cmd = std::process::Command::new("cmd.exe");
                    cmd.arg("/C");
                    cmd
                } else {
                    let mut cmd = std::process::Command::new("sh");
                    cmd.arg("-c");
                    cmd
                };
                let mut child = shell
                    .arg(&command)
                    .env("GATETERM_SESSION_ID", "21")
                    .env("GATETERM_HOOK_TOKEN", &token)
                    .env("GATETERM_HOOK_DEBUG", "1")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                {
                    let mut stdin = child.stdin.take().unwrap();
                    stdin.write_all(payload.as_bytes()).unwrap();
                    stdin.flush().unwrap();
                }
                child.wait_with_output().unwrap()
            }),
        )
        .await
        .unwrap()
        .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{event}: {stderr}");
        assert_eq!(output.stdout, b"{}", "{event}: {stderr}");
        let snapshot: Value = client.get(format!("http://{addr}/api/agents/sessions"))
            .bearer_auth("tok").send().await.unwrap().json().await.unwrap();
        assert!(
            !snapshot["sessions"].as_array().unwrap().is_empty(),
            "event={event} snapshot={snapshot} stderr={stderr}"
        );
        let session = &snapshot["sessions"][0];
        assert_eq!(session["agent_id"], "antigravity");
        assert_eq!(session["agent_session_id"], "agy-live");
        assert_eq!(session["session"], 21);
        assert_eq!(session["state"], expected);
        assert_eq!(session["supports_transcript"], true);
    }
    let chat: Value = client.get(format!("http://{addr}/api/agents/messages?agent_id=antigravity&agent_session_id=agy-live"))
        .bearer_auth("tok").send().await.unwrap().json().await.unwrap();
    assert_eq!(chat["source"], "transcript");
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 6);
    assert_eq!(messages[5]["blocks"][0]["kind"], "thinking");
}

#[test]
fn real_transcript_parses() {
    let msgs = parse(FIXTURE, 0);
    let shape: Vec<(String, Role, Vec<&str>)> = msgs
        .iter()
        .map(|m| {
            let kinds = m
                .blocks
                .iter()
                .map(|b| match b {
                    Block::Text { .. } => "text",
                    Block::Thinking { .. } => "thinking",
                    Block::ToolUse { .. } => "tool-use",
                    Block::ToolResult { ok: true, .. } => "ok",
                    Block::ToolResult { ok: false, .. } => "failed",
                })
                .collect();
            (m.id.clone(), m.role, kinds)
        })
        .collect();
    assert_eq!(
        shape,
        [
            ("step-0".to_string(), Role::User, vec!["text"]),
            ("step-1".to_string(), Role::Assistant, vec!["tool-use", "tool-use"]),
            ("step-2".to_string(), Role::User, vec!["ok"]),
            ("step-3".to_string(), Role::User, vec!["failed"]),
            ("step-4".to_string(), Role::Assistant, vec!["text"]),
        ]
    );
    // 用户消息只留 <USER_REQUEST> 里面的,agy 附加的元数据去掉
    let Block::Text { text } = &msgs[0].blocks[0] else { panic!() };
    assert!(text.starts_with("Using only your file viewing tool") && !text.contains("ADDITIONAL_METADATA"));
    // 工具入参压成一行:view_file 显示路径
    let Block::ToolUse { name, input } = &msgs[1].blocks[0] else { panic!() };
    assert_eq!((name.as_str(), input.ends_with("README.md")), ("view_file", true));
    // 结果去掉了 Created At / Completed At 元数据
    let Block::ToolResult { text, .. } = &msgs[2].blocks[0] else { panic!() };
    assert!(!text.starts_with("Created At:"));
    assert!(msgs.iter().all(|m| m.ts.is_some()));
}

#[test]
fn locate_by_conversation_id() {
    let home = tempfile::tempdir().unwrap();
    let logs = home.path().join(".gemini/antigravity-cli/brain/c-1/.system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(logs.join("transcript_full.jsonl"), "").unwrap();
    let brain_logs = home.path().join(".gemini/antigravity-cli/brain/.system_generated/logs");
    fs::create_dir_all(&brain_logs).unwrap();
    fs::write(brain_logs.join("transcript_full.jsonl"), "").unwrap();
    assert_eq!(locate(home.path(), "c-1"), Some(logs.join("transcript_full.jsonl")));
    for bad in ["", ".", "..", "../c-1", "C:", "D:foo", "c-1/sub", "c-1\\sub"] {
        assert_eq!(locate(home.path(), bad), None, "expected None for {bad:?}");
    }
}

#[tokio::test]
async fn subagent_hooks_are_ignored_and_do_not_supersede_main_conversation() {
    let a = find("antigravity").unwrap();
    assert!(
        a.parse(
            "SessionStart",
            &json!({"conversationId": "sub-1", "parentConversationId": "main-1"}),
        )
        .is_none()
    );
    assert!(
        a.parse(
            "SessionStart",
            &json!({"conversation_id": "sub-1b", "parent_conversation_id": "main-1"}),
        )
        .is_none()
    );
    assert!(
        a.parse(
            "SessionStart",
            &json!({"conversationId": "sub-2", "rootConversationId": "main-1"}),
        )
        .is_none()
    );
    assert!(
        a.parse(
            "PreInvocation",
            &json!({"conversation_id": "sub-2b", "root_conversation_id": "main-1"}),
        )
        .is_none()
    );
    assert!(
        a.parse(
            "SessionStart",
            &json!({"conversationId": "main-1", "rootConversationId": "main-1"}),
        )
        .is_some()
    );

    let e = env();
    let transcript = e.home.path().join("main-transcript.jsonl");
    fs::write(&transcript, FIXTURE).unwrap();
    let addr = common::start_test_server_at("tok", 1 << 16, Default::default(), vec![]).await;
    let client = reqwest::Client::new();

    for (cid, extra) in [
        ("main-1", json!({"transcriptPath": transcript, "workspacePaths": [e.home.path()]})),
        ("sub-1", json!({"parentConversationId": "main-1", "workspacePaths": [e.home.path()]})),
        ("sub-2", json!({"rootConversationId": "main-1", "workspacePaths": [e.home.path()]})),
    ] {
        let mut body = extra;
        body["conversationId"] = json!(cid);
        let r = client
            .post(format!("http://{addr}/hook/antigravity/session-start"))
            .header("Authorization", format!("Bearer {}", hook_token()))
            .header("X-Gateterm-Session", "1")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.text().await.unwrap(), "{}");
    }

    let snapshot: Value = client
        .get(format!("http://{addr}/api/agents/sessions"))
        .bearer_auth("tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sessions = snapshot["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["agent_session_id"], "main-1");

    let chat: Value = client
        .get(format!(
            "http://{addr}/api/agents/messages?agent_id=antigravity&agent_session_id=main-1"
        ))
        .bearer_auth("tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(chat["source"], "transcript");
    assert_eq!(chat["messages"].as_array().unwrap().len(), 5);
}

#[test]
fn accepts_snake_case_antigravity_payload_fields() {
    let a = find("antigravity").unwrap();
    let body = json!({
        "conversation_id": "c-snake",
        "workspace_paths": ["/w/snake"],
        "transcript_path": "/t/transcript_full.jsonl",
        "toolCall": { "name": "view_file", "args": {} },
    });
    assert_eq!(a.agent_session_id(&body).as_deref(), Some("c-snake"));
    let up = a.parse("PostToolUse", &body).unwrap();
    assert_eq!(up.state, Some(AgentState::Working));
    assert_eq!(up.detail.as_deref(), Some("view_file"));
    assert_eq!(up.cwd.as_deref(), Some("/w/snake"));
    assert_eq!(up.transcript.as_deref(), Some("/t/transcript_full.jsonl"));

    let cwd_fallback = json!({
        "conversation_id": "c-cwd",
        "cwd": "/w/fallback",
    });
    let up2 = a.parse("SessionStart", &cwd_fallback).unwrap();
    assert_eq!(up2.cwd.as_deref(), Some("/w/fallback"));
}

#[test]
fn pending_transcript_and_full_sibling_upgrade() {
    let e = env();
    let a = find("antigravity").unwrap();
    let fresh_brain = e.home.path().join(".gemini/antigravity-cli/brain/c-fresh");
    fs::create_dir_all(&fresh_brain).unwrap();
    let missing_log = fresh_brain.join(".system_generated/logs/transcript_full.jsonl");

    assert!(a.is_pending_transcript(e.home.path(), "c-fresh", &missing_log));
    assert!(!a.is_pending_transcript(e.home.path(), "c-missing", &missing_log));
    for bad in ["", ".", "..", "../escape", "C:", "D:foo"] {
        assert!(
            !a.is_pending_transcript(e.home.path(), bad, &missing_log),
            "expected is_pending_transcript=false for {bad:?}"
        );
    }

    let only_dir = e.home.path().join("only");
    fs::create_dir_all(&only_dir).unwrap();
    let only_compact = only_dir.join("transcript.jsonl");
    fs::write(&only_compact, "").unwrap();
    assert_eq!(a.preferred_transcript_path(&only_compact), None);

    let both_dir = e.home.path().join("both");
    fs::create_dir_all(&both_dir).unwrap();
    let compact = both_dir.join("transcript.jsonl");
    let full = both_dir.join("transcript_full.jsonl");
    fs::write(&compact, "").unwrap();
    fs::write(&full, "").unwrap();
    assert_eq!(a.preferred_transcript_path(&compact), Some(full));
}
