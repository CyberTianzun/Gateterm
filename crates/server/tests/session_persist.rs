mod common;

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gateterm_protocol::AgentState;
use gateterm_server::agent::detect::DetectEnv;
use gateterm_server::agent::store::{AgentSessionStore, Update};
use gateterm_server::app::AppState;
use gateterm_server::config::WindowSize;
use gateterm_server::session::manager::SessionManager;
use gateterm_server::session::persist::{
    SavedSession, collect_snapshot, save_snapshot, take_and_restore_snapshot_with_env,
};

fn make_app_state() -> AppState {
    AppState {
        manager: SessionManager::new(1 << 20, WindowSize::default()),
        token: "test-token".into(),
        launchers: Arc::new(gateterm_server::launcher::providers(&[])),
        listen_port: 7683,
        agents: Default::default(),
        agent_sessions: Arc::new(AgentSessionStore::new()),
        cloud: Default::default(),
        web_title: Default::default(),
        mcp: Default::default(),
        files: Default::default(),
        preview_tickets: Arc::new(gateterm_server::files::tickets::PreviewTicketStore::new()),
    }
}

fn kill_all(manager: &SessionManager) {
    let ids: Vec<u64> = manager.list().into_iter().map(|s| s.id).collect();
    for id in ids {
        manager.kill(id);
    }
}

fn write_fake_codex_cli(bin_dir: &Path) {
    #[cfg(windows)]
    {
        let script = bin_dir.join("codex.cmd");
        // Print arguments and current working directory, then stay alive briefly so PTY captures output
        fs::write(
            &script,
            "@echo off\r\necho RESUME_ARGS=%1:%2\r\necho RESUME_CWD=%CD%\r\nping -n 4 127.0.0.1 >nul\r\n",
        )
        .unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = bin_dir.join("codex");
        fs::write(
            &script,
            "#!/bin/sh\nprintf 'RESUME_ARGS=%s:%s\\nRESUME_CWD=%s\\n' \"$1\" \"$2\" \"$(pwd)\"\nsleep 3\n",
        )
        .unwrap();
        let mut perms = fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).unwrap();
    }
}

#[tokio::test]
async fn plain_terminals_roundtrip_command_cwd_order_and_manual_rename_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let work_a = tmp.path().join("proj-a");
    let work_b = tmp.path().join("proj-b");
    fs::create_dir_all(&work_a).unwrap();
    fs::create_dir_all(&work_b).unwrap();
    let snap_path = tmp.path().join("saved-sessions-test.json");

    let state1 = make_app_state();
    let s1 = state1
        .manager
        .create(
            Some("Shell A".into()),
            common::long_lived_cmd(),
            Some(work_a.to_string_lossy().into_owned()),
        )
        .unwrap();
    let s2 = state1
        .manager
        .create(
            Some("Initial Name".into()),
            common::long_lived_cmd(),
            Some(work_b.to_string_lossy().into_owned()),
        )
        .unwrap();
    assert!(state1.manager.rename(s2.id, "Pinned Tab"));

    let snapshot = collect_snapshot(&state1.manager, &state1.agent_sessions, tmp.path());
    assert_eq!(snapshot.sessions.len(), 2);
    save_snapshot(&snap_path, &snapshot).unwrap();
    assert!(snap_path.is_file());
    kill_all(&state1.manager);

    let state2 = make_app_state();
    let env = DetectEnv {
        home: tmp.path().to_path_buf(),
        path: std::env::var_os("PATH"),
    };
    let restored_ids = take_and_restore_snapshot_with_env(&snap_path, &state2, env).await;
    assert!(!snap_path.exists(), "snapshot file must be consumed one-shot");
    assert_eq!(restored_ids.len(), 2);

    let list = state2.manager.list();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].name, "Shell A");
    assert_eq!(list[0].cwd.as_deref(), Some(work_a.to_string_lossy().as_ref()));
    assert_eq!(list[1].name, "Pinned Tab");
    assert_eq!(list[1].cwd.as_deref(), Some(work_b.to_string_lossy().as_ref()));

    // Manual rename lock must survive restoration so auto_rename cannot overwrite it
    assert!(!state2.manager.auto_rename(list[1].id, "Overwrite Attempt"));
    assert_eq!(state2.manager.get(list[1].id).unwrap().info().name, "Pinned Tab");
    // Unpinned session still accepts auto_rename
    assert!(state2.manager.auto_rename(list[0].id, "Auto Title"));

    let _ = s1;
    kill_all(&state2.manager);
}

#[tokio::test]
async fn hooked_agent_session_restores_via_adapter_resume_command_in_agent_cwd_and_seeds_store() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let agent_cwd = tmp.path().join("agent-repo");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&agent_cwd).unwrap();
    write_fake_codex_cli(&bin_dir);

    let transcript_file = tmp
        .path()
        .join(".codex/sessions/2026/12/17/rollout-550e8400.jsonl");
    fs::create_dir_all(transcript_file.parent().unwrap()).unwrap();
    fs::write(&transcript_file, "{\"type\":\"session_meta\"}\n").unwrap();

    let state1 = make_app_state();
    let pty = state1
        .manager
        .create(Some("Fix sidebar".into()), common::long_lived_cmd(), None)
        .unwrap();
    state1.agent_sessions.apply(
        "codex",
        "550e8400-e29b-41d4-a716-446655440000",
        Some(pty.id),
        Update {
            state: Some(AgentState::Idle),
            cwd: Some(agent_cwd.to_string_lossy().into_owned()),
            title: Some("Fix sidebar layout".into()),
            transcript: Some(transcript_file.to_string_lossy().into_owned()),
            ..Default::default()
        },
    );

    let snap_path = tmp.path().join("saved-sessions-agent.json");
    let snapshot = collect_snapshot(&state1.manager, &state1.agent_sessions, tmp.path());
    assert_eq!(snapshot.sessions.len(), 1);
    assert!(matches!(snapshot.sessions[0], SavedSession::Agent { .. }));
    save_snapshot(&snap_path, &snapshot).unwrap();
    kill_all(&state1.manager);

    let mut path_entries = vec![bin_dir.clone()];
    if let Some(sys_path) = std::env::var_os("PATH") {
        path_entries.extend(std::env::split_paths(&sys_path));
    }
    let combined_path = std::env::join_paths(path_entries).unwrap();

    let state2 = make_app_state();
    let env = DetectEnv {
        home: tmp.path().to_path_buf(),
        path: Some(combined_path),
    };
    let restored = take_and_restore_snapshot_with_env(&snap_path, &state2, env).await;
    assert!(!snap_path.exists());
    assert_eq!(restored.len(), 1);
    let restored_id = restored[0];

    let seeded = state2
        .agent_sessions
        .snapshot("codex", "550e8400-e29b-41d4-a716-446655440000")
        .expect("agent session should be pre-warmed immediately on restore");
    assert_eq!(seeded.session, Some(restored_id));

    let restored_session = state2.manager.get(restored_id).unwrap();
    let expected_args = "RESUME_ARGS=resume:550e8400-e29b-41d4-a716-446655440000";
    let expected_cwd = format!("RESUME_CWD={}", agent_cwd.display());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let screen = restored_session.plain_text_screen(50).text;
        if screen.contains(expected_args) && screen.contains(&expected_cwd) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected {expected_args:?} and {expected_cwd:?} in screen, got:\n{screen}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Re-snapshotting a restored Agent session must preserve the original plain-terminal
    // fallback_command rather than overwriting it with the Agent resume command.
    let second_snapshot = collect_snapshot(&state2.manager, &state2.agent_sessions, tmp.path());
    assert_eq!(second_snapshot.sessions.len(), 1);
    match &second_snapshot.sessions[0] {
        SavedSession::Agent {
            fallback_command, ..
        } => {
            assert_eq!(
                fallback_command,
                &common::long_lived_cmd(),
                "second-cycle snapshot must preserve original fallback_command, not resume_cmd"
            );
        }
        other => panic!("expected SavedSession::Agent on second snapshot, got {other:?}"),
    }

    kill_all(&state2.manager);
}

#[tokio::test]
async fn corrupt_snapshot_is_deleted_and_missing_agent_directory_degrades_to_plain_terminal() {
    let tmp = tempfile::tempdir().unwrap();
    let corrupt_path = tmp.path().join("corrupt.json");
    fs::write(&corrupt_path, b"{ not valid json").unwrap();

    let state = make_app_state();
    let env = DetectEnv {
        home: tmp.path().to_path_buf(),
        path: std::env::var_os("PATH"),
    };
    let empty = take_and_restore_snapshot_with_env(&corrupt_path, &state, env.clone()).await;
    assert!(empty.is_empty());
    assert!(!corrupt_path.exists(), "corrupt snapshot must still be deleted");

    // Unsupported future schema versions must be discarded one-shot without spawning sessions
    let future_path = tmp.path().join("future-version.json");
    fs::write(
        &future_path,
        r#"{"version":99,"saved_at":100,"sessions":[{"kind":"terminal","name":"Future","manual_name":false,"command":null,"cwd":null}]}"#,
    )
    .unwrap();
    let future_restored =
        take_and_restore_snapshot_with_env(&future_path, &state, env.clone()).await;
    assert!(future_restored.is_empty());
    assert!(!future_path.exists(), "unsupported-version snapshot must still be deleted");
    assert!(state.manager.list().is_empty());

    // Agent entry whose directory was deleted degrades to plain terminal preserving tab name
    let missing_dir = tmp.path().join("deleted-workspace");
    let degrade_path = tmp.path().join("degrade.json");
    let snapshot = gateterm_server::session::persist::SavedSessionsFile {
        version: 1,
        saved_at: 100,
        sessions: vec![SavedSession::Agent {
            name: "Preserved Agent Tab".into(),
            manual_name: true,
            agent_id: "codex".into(),
            agent_session_id: "550e8400-e29b-41d4-a716-446655440000".into(),
            cwd: Some(missing_dir.to_string_lossy().into_owned()),
            transcript: None,
            title: Some("Preserved Agent Tab".into()),
            fallback_command: common::long_lived_cmd(),
        }],
    };
    save_snapshot(&degrade_path, &snapshot).unwrap();

    let restored = take_and_restore_snapshot_with_env(&degrade_path, &state, env).await;
    assert!(!degrade_path.exists());
    assert_eq!(restored.len(), 1);
    let info = state.manager.get(restored[0]).unwrap().info();
    assert_eq!(info.name, "Preserved Agent Tab");

    kill_all(&state.manager);
}
