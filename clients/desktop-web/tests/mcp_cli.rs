//! `gateterm-desktop-web cli ...` headless short-circuit & Supervisor discovery lifecycle tests.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use gateterm_desktop_web::supervisor::Supervisor;
use gateterm_server::config::{McpConfig, WindowSize};
use gateterm_server::mcp::discovery::{
    discover_live_instances_in, InstanceKind, INSTANCES_DIR_ENV,
};

fn run_cli(args: &[&str], config_dir: &Path, instances_dir: &Path) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_gateterm-desktop-web"));
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("APPDATA", config_dir)
        .env("XDG_CONFIG_HOME", config_dir)
        .env(INSTANCES_DIR_ENV, instances_dir)
        .env_remove("GATETERM_URL")
        .env_remove("GATETERM_TOKEN")
        .env_remove("GATETERM_SERVER_ID");
    #[cfg(unix)]
    command.env("HOME", config_dir);

    let mut child = command.spawn().expect("failed to spawn gateterm-desktop-web");
    let mut child_stdout = child.stdout.take().expect("stdout piped");
    let mut child_stderr = child.stderr.take().expect("stderr piped");
    let stdout_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = child_stdout.read_to_end(&mut buf);
        buf
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = child_stderr.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            panic!(
                "desktop-web cli {args:?} did not exit within 15s; it may have entered GUI startup"
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    let stdout = stdout_reader.join().expect("stdout reader panicked");
    let stderr = stderr_reader.join().expect("stderr reader panicked");
    Output {
        status,
        stdout,
        stderr,
    }
}

#[test]
fn desktop_web_cli_short_circuits_without_initializing_gui_or_config() {
    let config_dir = tempfile::tempdir().unwrap();
    let instances_dir = tempfile::tempdir().unwrap();

    let help = run_cli(&["cli", "--help"], config_dir.path(), instances_dir.path());
    assert!(help.status.success(), "help failed: {help:?}");
    assert!(help.stderr.is_empty(), "unexpected stderr: {help:?}");
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(
        help_stdout.contains("list-sessions"),
        "help missing list-sessions: {help_stdout}"
    );
    assert!(
        help_stdout.contains("send-input"),
        "help missing send-input: {help_stdout}"
    );
    assert_eq!(
        std::fs::read_dir(config_dir.path()).unwrap().count(),
        0,
        "cli --help initialized desktop config/logs/lock"
    );

    let instances = run_cli(&["cli", "instances"], config_dir.path(), instances_dir.path());
    assert!(instances.status.success(), "instances failed: {instances:?}");
    assert!(
        instances.stderr.is_empty(),
        "unexpected stderr: {instances:?}"
    );
    assert_eq!(
        std::fs::read_dir(config_dir.path()).unwrap().count(),
        0,
        "cli instances initialized desktop config/logs/lock"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_web_cli_calls_live_server_end_to_end() {
    let config_dir = tempfile::tempdir().unwrap();
    let instances_dir = tempfile::tempdir().unwrap();

    let mut sup = Supervisor::new(
        1 << 20,
        WindowSize::default(),
        &[],
        Default::default(),
        Some("Desktop E2E".into()),
        McpConfig {
            enabled: true,
            ..Default::default()
        },
    )
    .with_instances_dir(instances_dir.path().to_path_buf());

    let _addr = sup
        .restart("127.0.0.1:0".parse().unwrap(), "e2e-token".into())
        .await
        .unwrap();
    let expected_id = sup.manager().instance_id().to_string();

    let cfg_path = config_dir.path().to_path_buf();
    let inst_path = instances_dir.path().to_path_buf();
    let status_out = tokio::task::spawn_blocking(move || {
        run_cli(&["cli", "status", "--json"], &cfg_path, &inst_path)
    })
    .await
    .unwrap();
    assert!(
        status_out.status.success(),
        "cli status --json failed: {status_out:?}"
    );
    assert!(
        status_out.stderr.is_empty(),
        "unexpected stderr: {status_out:?}"
    );
    let status_json: serde_json::Value =
        serde_json::from_slice(&status_out.stdout).expect("status --json output must be JSON");
    assert_eq!(
        status_json["server"]["instance_id"].as_str(),
        Some(expected_id.as_str()),
        "status JSON did not match running Supervisor instance_id: {status_json}"
    );

    let cfg_path = config_dir.path().to_path_buf();
    let inst_path = instances_dir.path().to_path_buf();
    let list_out = tokio::task::spawn_blocking(move || {
        run_cli(&["cli", "list-sessions"], &cfg_path, &inst_path)
    })
    .await
    .unwrap();
    assert!(
        list_out.status.success(),
        "cli list-sessions failed: {list_out:?}"
    );
    assert!(
        list_out.stderr.is_empty(),
        "unexpected stderr: {list_out:?}"
    );
}

#[tokio::test]
async fn supervisor_discovery_survives_cross_port_rebind_and_updates_title_and_cleans_on_drop() {
    let instances_dir = tempfile::tempdir().unwrap();

    let mut sup = Supervisor::new(
        1 << 20,
        WindowSize::default(),
        &[],
        Default::default(),
        None,
        Default::default(),
    )
    .with_instances_dir(instances_dir.path().to_path_buf());

    let expected_id = sup.manager().instance_id().to_string();

    let p1 = sup
        .restart("127.0.0.1:0".parse().unwrap(), "token-1".into())
        .await
        .unwrap();

    let live = discover_live_instances_in(instances_dir.path());
    assert_eq!(live.len(), 1, "expected 1 discovery record, got {live:?}");
    assert_eq!(live[0].instance_id, expected_id);
    assert_eq!(live[0].kind, InstanceKind::DesktopWeb);
    assert_eq!(live[0].port, p1.port());
    assert_eq!(live[0].token, "token-1");

    sup.set_web_title(Some("Desk Web".into()));
    let live = discover_live_instances_in(instances_dir.path());
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].name, "Desk Web");

    let p2 = sup
        .restart("127.0.0.1:0".parse().unwrap(), "token-2".into())
        .await
        .unwrap();
    assert_ne!(p1.port(), p2.port(), "ephemeral port rebind should change port");

    let live = discover_live_instances_in(instances_dir.path());
    assert_eq!(
        live.len(),
        1,
        "discovery record must survive cross-port rebind: {live:?}"
    );
    assert_eq!(live[0].instance_id, expected_id);
    assert_eq!(live[0].kind, InstanceKind::DesktopWeb);
    assert_eq!(live[0].port, p2.port());
    assert_eq!(live[0].token, "token-2");
    assert_eq!(live[0].name, "Desk Web");

    drop(sup);

    assert!(
        discover_live_instances_in(instances_dir.path()).is_empty(),
        "discovery record should be removed synchronously on Supervisor drop"
    );
    assert_eq!(
        std::fs::read_dir(instances_dir.path()).unwrap().count(),
        0,
        "discovery file should be deleted on Supervisor drop"
    );
}
