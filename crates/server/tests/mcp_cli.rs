use std::io::Write;
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gateterm_server::agent::store::hook_token;
use gateterm_server::app::{serve, AppState};
use gateterm_server::config::{McpConfig, WindowSize};
use gateterm_server::mcp::discovery::{InstanceKind, InstanceRegistration, INSTANCES_DIR_ENV};
use gateterm_server::session::manager::SessionManager;
use serde_json::Value;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_gateterm-server")
}

fn long_shell_cmd() -> Vec<String> {
    #[cfg(unix)]
    return vec!["/bin/sh".into(), "-i".into()];
    #[cfg(windows)]
    {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        vec![format!(r"{root}\System32\cmd.exe")]
    }
}

async fn start_live_server(token: &str, name: &str) -> (SocketAddr, String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = AppState {
        manager: SessionManager::new(1 << 20, WindowSize::default()),
        token: token.into(),
        launchers: Arc::new(gateterm_server::launcher::providers(&Vec::new())),
        listen_port: addr.port(),
        agents: Default::default(),
        agent_sessions: Arc::new(gateterm_server::agent::store::AgentSessionStore::new()),
        cloud: Default::default(),
        web_title: Default::default(),
        mcp: McpConfig {
            enabled: true,
            name: Some(name.into()),
            description: Some("e2e test node".into()),
        },
        files: Default::default(),
        preview_tickets: Arc::new(gateterm_server::files::tickets::PreviewTicketStore::new()),
    };
    let instance_id = state.manager.instance_id().to_string();
    let handle = tokio::spawn(async move {
        let _ = serve(listener, state).await;
    });
    (addr, instance_id, handle)
}

async fn run_cli(
    args: &[&str],
    instances_dir: &Path,
    extra_env: &[(&str, &str)],
    stdin_bytes: Option<&[u8]>,
) -> Output {
    let args_owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let dir_owned = instances_dir.to_path_buf();
    let extra_owned: Vec<(String, String)> = extra_env
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    let stdin_owned = stdin_bytes.map(|b| b.to_vec());

    tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(bin_path());
        cmd.args(&args_owned)
            .env_remove("GATETERM_URL")
            .env_remove("GATETERM_TOKEN")
            .env_remove("GATETERM_SERVER_ID")
            .env(INSTANCES_DIR_ENV, &dir_owned)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in &extra_owned {
            cmd.env(k, v);
        }
        if stdin_owned.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }
        let mut child = cmd.spawn().expect("failed to spawn gateterm-server");
        if let Some(bytes) = stdin_owned {
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(&bytes).unwrap();
        }
        child.wait_with_output().expect("failed to wait on gateterm-server")
    })
    .await
    .unwrap()
}

fn assert_ok(out: &Output, ctx: &str) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        out.status.success(),
        "{ctx} failed (status={:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status.code()
    );
    assert!(
        stderr.is_empty(),
        "{ctx} produced unexpected stderr:\n{stderr}"
    );
    stdout
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateterm_server_cli_full_tool_flow_via_url_and_auto_discovery() {
    let token = "e2e-flow-secret-tok";
    let (addr, instance_id, server_handle) = start_live_server(token, "cli-e2e-node").await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("instances");
    let empty_dir = tmp.path().join("empty_instances");
    std::fs::create_dir_all(&empty_dir).unwrap();

    let reg = InstanceRegistration::register_in(
        dir.clone(),
        InstanceKind::Server,
        instance_id.clone(),
        addr,
        token.into(),
        "cli-e2e-node".into(),
    )
    .unwrap();

    // 1. status (auto-discovery, text + --json)
    let status_text = assert_ok(&run_cli(&["cli", "status"], &dir, &[], None).await, "cli status");
    assert!(status_text.contains("cli-e2e-node"), "status: {status_text}");
    assert!(!status_text.contains(token), "status leaked token");

    let status_json_str = assert_ok(
        &run_cli(&["cli", "status", "--json"], &dir, &[], None).await,
        "cli status --json",
    );
    let status_json: Value = serde_json::from_str(&status_json_str).unwrap();
    assert_eq!(status_json["enabled"], true);
    assert_eq!(status_json["server"]["instance_id"], instance_id);

    // 2. tools (auto-discovery)
    let tools_text = assert_ok(&run_cli(&["cli", "tools"], &dir, &[], None).await, "cli tools");
    assert!(tools_text.contains("list_sessions"));
    assert!(tools_text.contains("send_input"));
    assert!(tools_text.contains("answer_approval"));

    // 3. list-sessions & list_launchers
    let ls_text = assert_ok(
        &run_cli(&["cli", "list-sessions"], &dir, &[], None).await,
        "cli list-sessions",
    );
    assert!(ls_text.contains("cli-e2e-node"));

    let _launchers = assert_ok(
        &run_cli(&["cli", "list_launchers"], &dir, &[], None).await,
        "cli list_launchers",
    );

    // 4. new-session
    let shell_cmd = long_shell_cmd();
    let mut new_args = vec!["cli", "new-session", "--name", "cli-demo", "--json", "--"];
    for part in &shell_cmd {
        new_args.push(part.as_str());
    }
    let created_str = assert_ok(
        &run_cli(&new_args, &dir, &[], None).await,
        "cli new-session",
    );
    let created: Value = serde_json::from_str(&created_str).unwrap();
    let sid = created["session"]["id"].as_u64().unwrap();
    let sid_str = sid.to_string();

    // Wait briefly until shell has rendered initial prompt.
    let prompt_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < prompt_deadline {
        let out = assert_ok(
            &run_cli(&["cli", "read-session", &sid_str], &dir, &[], None).await,
            "cli read-session poll",
        );
        if !out.trim().is_empty() {
            tokio::time::sleep(Duration::from_millis(150)).await;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 5. read-session
    let read_out = assert_ok(
        &run_cli(&["cli", "read-session", &sid_str], &dir, &[], None).await,
        "cli read-session",
    );
    assert!(!read_out.trim().is_empty());

    // 6. send-input --stdin --enter --wait-ms 2000
    let send_out = assert_ok(
        &run_cli(
            &["cli", "send-input", &sid_str, "--stdin", "--enter", "--wait-ms", "2000"],
            &dir,
            &[],
            Some(b"echo CLI_STDIN_MARKER"),
        )
        .await,
        "cli send-input --stdin",
    );
    assert!(
        send_out.contains("CLI_STDIN_MARKER"),
        "expected marker in send-input output:\n{send_out}"
    );

    // 7. list-pending-approvals & answer-approval
    let http_client = reqwest::Client::builder().no_proxy().build().unwrap();
    let hook_task = tokio::spawn({
        let http_client = http_client.clone();
        async move {
            http_client
                .post(format!("http://{addr}/hook/claude-code/permission-request"))
                .header("Authorization", format!("Bearer {}", hook_token()))
                .header("X-Gateterm-Session", sid.to_string())
                .header("Content-Type", "application/json")
                .body(
                    r#"{"session_id":"cli-ag-1","tool_name":"Bash","tool_input":{"command":"git status"}}"#,
                )
                .send()
                .await
                .unwrap()
        }
    });

    let mut pending_id = String::new();
    let pending_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < pending_deadline {
        let out = assert_ok(
            &run_cli(&["cli", "list-pending-approvals", "--json"], &dir, &[], None).await,
            "cli list-pending-approvals",
        );
        let parsed: Value = serde_json::from_str(&out).unwrap();
        if let Some(pid) = parsed["pending"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|p| p["id"].as_str())
        {
            pending_id = pid.to_string();
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(!pending_id.is_empty(), "expected pending approval to appear");

    let answer_out = assert_ok(
        &run_cli(
            &["cli", "answer-approval", &pending_id, "--decision", "allow"],
            &dir,
            &[],
            None,
        )
        .await,
        "cli answer-approval",
    );
    assert!(
        answer_out.contains(&pending_id) || answer_out.contains("allow"),
        "unexpected answer-approval output: {answer_out}"
    );
    let hook_resp = tokio::time::timeout(Duration::from_secs(5), hook_task)
        .await
        .expect("hook request should unblock")
        .unwrap();
    assert_eq!(hook_resp.status(), 200);

    // 8. kill-session
    let kill_out = assert_ok(
        &run_cli(&["cli", "kill-session", &sid_str], &dir, &[], None).await,
        "cli kill-session",
    );
    assert!(kill_out.contains(&sid_str));

    // 9. generic call
    let call_out = assert_ok(
        &run_cli(
            &["cli", "call", "list_sessions", "--args", "{}"],
            &dir,
            &[],
            None,
        )
        .await,
        "cli call list_sessions",
    );
    assert!(call_out.contains("cli-e2e-node"));

    // 10. remote --url http://127.0.0.1:<port>/#token=<tok> (without discovery dir)
    let url_with_frag = format!("http://{addr}/#token={token}");
    let remote_status = assert_ok(
        &run_cli(
            &["cli", "--url", &url_with_frag, "status", "--json"],
            &empty_dir,
            &[],
            None,
        )
        .await,
        "cli --url #token status",
    );
    let remote_json: Value = serde_json::from_str(&remote_status).unwrap();
    assert_eq!(remote_json["server"]["instance_id"], instance_id);

    // 11. top-level fallback merge: gateterm-server --token <tok> cli --port <port> status
    let port_str = addr.port().to_string();
    let merged_status = assert_ok(
        &run_cli(
            &["--token", token, "cli", "--port", &port_str, "status", "--json"],
            &empty_dir,
            &[],
            None,
        )
        .await,
        "gateterm-server --token cli --port status",
    );
    let merged_json: Value = serde_json::from_str(&merged_status).unwrap();
    assert_eq!(merged_json["server"]["instance_id"], instance_id);

    drop(reg);
    server_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateterm_server_cli_multi_instance_refusal_and_server_id_self_match() {
    let tok1 = "multi-secret-tok-1";
    let tok2 = "multi-secret-tok-2";
    let (addr1, id1, h1) = start_live_server(tok1, "node-one").await;
    let (addr2, id2, h2) = start_live_server(tok2, "node-two").await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("instances");
    let reg1 = InstanceRegistration::register_in(
        dir.clone(),
        InstanceKind::Server,
        id1.clone(),
        addr1,
        tok1.into(),
        "node-one".into(),
    )
    .unwrap();
    let reg2 = InstanceRegistration::register_in(
        dir.clone(),
        InstanceKind::Server,
        id2.clone(),
        addr2,
        tok2.into(),
        "node-two".into(),
    )
    .unwrap();

    // Without GATETERM_SERVER_ID or --port: exit 1, list both instances without leaking tokens.
    let refused = run_cli(&["cli", "list-sessions"], &dir, &[], None).await;
    assert_eq!(refused.status.code(), Some(1));
    assert!(refused.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("node-one"), "missing node-one: {stderr}");
    assert!(stderr.contains("node-two"), "missing node-two: {stderr}");
    assert!(
        stderr.contains(&addr1.port().to_string()),
        "missing port1: {stderr}"
    );
    assert!(
        stderr.contains(&addr2.port().to_string()),
        "missing port2: {stderr}"
    );
    assert!(!stderr.contains(tok1), "leaked tok1: {stderr}");
    assert!(!stderr.contains(tok2), "leaked tok2: {stderr}");

    // With GATETERM_SERVER_ID=<id2>: exit 0, hits node-two.
    let self_out = assert_ok(
        &run_cli(
            &["cli", "status", "--json"],
            &dir,
            &[("GATETERM_SERVER_ID", &id2)],
            None,
        )
        .await,
        "cli status with GATETERM_SERVER_ID",
    );
    let parsed: Value = serde_json::from_str(&self_out).unwrap();
    assert_eq!(parsed["server"]["instance_id"], id2);

    drop((reg1, reg2));
    h1.abort();
    h2.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateterm_server_registers_and_cleans_up_discovery_file() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("instances");
    let cfg_path = tmp.path().join("empty.toml");
    std::fs::write(&cfg_path, "").unwrap();

    let child = Command::new(bin_path())
        .args(["--port", "0", "--no-agent-prompt", "--config"])
        .arg(&cfg_path)
        .env(INSTANCES_DIR_ENV, &dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn gateterm-server daemon");
    let mut guard = ChildGuard(Some(child));

    // Wait until <dir>/*.json appears.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut found_json = None;
    while Instant::now() < deadline {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("json") {
                    found_json = Some(p);
                    break;
                }
            }
        }
        if found_json.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let discovery_file = found_json.expect("expected gateterm-server to write discovery json file");

    // Zero URL/token args: only GATETERM_INSTANCES_DIR is set.
    let status_out = assert_ok(
        &run_cli(&["cli", "status"], &dir, &[], None).await,
        "cli status against spawned gateterm-server",
    );
    assert!(
        status_out.contains("MCP enabled: true"),
        "unexpected status output: {status_out}"
    );

    #[cfg(unix)]
    {
        let mut child = guard.0.take().unwrap();
        let pid = child.id().to_string();
        let kill_status = Command::new("kill")
            .args(["-INT", &pid])
            .status()
            .expect("failed to run kill -INT");
        assert!(kill_status.success());
        let exit = tokio::task::spawn_blocking(move || child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(exit.success(), "expected clean SIGINT exit, got {exit:?}");
        assert!(
            !discovery_file.exists(),
            "expected discovery file {} to be removed on SIGINT",
            discovery_file.display()
        );
    }

    #[cfg(windows)]
    {
        let mut child = guard.0.take().unwrap();
        let _ = child.kill();
        let _ = child.wait();
        let _ = assert_ok(
            &run_cli(&["cli", "instances"], &dir, &[], None).await,
            "cli instances pruning dead server",
        );
        assert!(
            !discovery_file.exists(),
            "expected dead discovery file {} to be pruned",
            discovery_file.display()
        );
    }
}
