//! `gateterm-desktop-native cli ...` headless short-circuit & LocalServerSupervisor discovery lifecycle tests.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use gateterm_desktop_native::local_server::LocalServerSupervisor;
use gateterm_server::config::Config as ServerConfig;
use gateterm_server::mcp::discovery::{
    INSTANCES_DIR_ENV, InstanceKind, discover_live_instances_in,
};

fn run_cli(args: &[&str], config_dir: &Path, instances_dir: &Path) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_gateterm-desktop-native"));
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

    let mut child = command
        .spawn()
        .expect("failed to spawn gateterm-desktop-native");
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
                "desktop-native cli {args:?} did not exit within 15s; it may have entered GUI startup"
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
fn desktop_native_cli_short_circuits_without_launching_gui() {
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
        "cli --help initialized desktop-native config/logs"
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
        "cli instances initialized desktop-native config/logs"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_server_supervisor_discovery_lifecycle_rebind_title_and_cli_e2e() {
    let config_dir = tempfile::tempdir().unwrap();
    let instances_dir = tempfile::tempdir().unwrap();

    let mut cfg = ServerConfig::default();
    cfg.mcp.enabled = true;
    cfg.mcp.name = None;
    cfg.clipboard.host_watch = false;
    cfg.agents.transcript_enabled = false;
    let mut sup = LocalServerSupervisor::from_config(cfg)
        .with_instances_dir(instances_dir.path().to_path_buf());
    let expected_id = sup.manager().instance_id().to_string();

    let p1 = sup
        .start_or_rebind("127.0.0.1:0".parse().unwrap(), "native-tok-1".into())
        .await
        .unwrap();

    let live = discover_live_instances_in(instances_dir.path());
    assert_eq!(live.len(), 1, "expected 1 discovery record, got {live:?}");
    assert_eq!(live[0].instance_id, expected_id);
    assert_eq!(live[0].kind, InstanceKind::DesktopNative);
    assert_eq!(live[0].port, p1.port());
    assert_eq!(live[0].token, "native-tok-1");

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
        "status JSON did not match running LocalServerSupervisor instance_id: {status_json}"
    );

    sup.set_web_title(Some("Native Box".into()));
    let live = discover_live_instances_in(instances_dir.path());
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].name, "Native Box");

    let p2 = sup
        .start_or_rebind("127.0.0.1:0".parse().unwrap(), "native-tok-2".into())
        .await
        .unwrap();
    assert_ne!(
        p1.port(),
        p2.port(),
        "ephemeral port rebind should change port"
    );

    let live = discover_live_instances_in(instances_dir.path());
    assert_eq!(
        live.len(),
        1,
        "discovery record must survive cross-port rebind: {live:?}"
    );
    assert_eq!(live[0].instance_id, expected_id);
    assert_eq!(live[0].kind, InstanceKind::DesktopNative);
    assert_eq!(live[0].port, p2.port());
    assert_eq!(live[0].token, "native-tok-2");
    assert_eq!(live[0].name, "Native Box");

    sup.shutdown_all();

    assert!(
        discover_live_instances_in(instances_dir.path()).is_empty(),
        "discovery record should be removed on shutdown_all"
    );
    assert_eq!(
        std::fs::read_dir(instances_dir.path()).unwrap().count(),
        0,
        "discovery file should be deleted on shutdown_all"
    );
}
