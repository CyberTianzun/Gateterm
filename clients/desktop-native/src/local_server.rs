//! Embedded local `gateterm-server` supervisor for `clients/desktop-native`.
//!
//! Holds `SessionManager` and `AgentSessionStore` across HTTP listener restarts so
//! active local PTY sessions survive port/token reconfigurations, and spawns the Cloud
//! push notifier and Agent transcript indexer just like `clients/desktop-web`.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use gateterm_server::app::{AppState, serve};
use gateterm_server::config::{AgentsConfig, Config as ServerConfig, FilesConfig, McpConfig};
use gateterm_server::launcher::LauncherProvider;
use gateterm_server::mcp::ServerIdentity;
use gateterm_server::mcp::discovery::{InstanceKind, InstanceRegistration};
use gateterm_server::session::manager::SessionManager;
use tokio::net::TcpListener;

const BIND_RETRIES: usize = 10;
const BIND_RETRY_INTERVAL: Duration = Duration::from_millis(20);
const DEFAULT_BUFFER_CAP: usize = 1024 * 1024;
pub const SNAPSHOT_APP_SLUG: &str = "desktop-native";

pub fn default_snapshot_path() -> Option<std::path::PathBuf> {
    gateterm_server::session::persist::default_snapshot_path(SNAPSHOT_APP_SLUG)
}

pub fn display_host(ip: IpAddr) -> String {
    if ip.is_unspecified() {
        "127.0.0.1".to_string()
    } else if ip.is_ipv6() {
        format!("[{ip}]")
    } else {
        ip.to_string()
    }
}

pub fn format_embedded_access_url(base_url: &str, token: &str, title: Option<&str>) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    ser.append_pair("token", token);
    if let Some(t) = gateterm_server::config::normalize_web_title(title.map(str::to_string)) {
        ser.append_pair("title", &t);
    }
    let fragment = ser.finish();
    format!("{}/#{fragment}", base_url.trim_end_matches('/'))
}

struct RunningListener {
    listen: SocketAddr,
    token: String,
    join: tokio::task::JoinHandle<()>,
    discovery: Option<InstanceRegistration>,
}

pub struct LocalServerSupervisor {
    manager: Arc<SessionManager>,
    launchers: Arc<Vec<Box<dyn LauncherProvider>>>,
    agents: AgentsConfig,
    agent_sessions: Arc<gateterm_server::agent::store::AgentSessionStore>,
    cloud: gateterm_server::cloud::creds::SharedCreds,
    web_title: gateterm_server::config::SharedWebTitle,
    mcp: McpConfig,
    files: FilesConfig,
    instances_dir: Option<PathBuf>,
    running: Option<RunningListener>,
}

impl LocalServerSupervisor {
    pub fn from_system_config() -> Self {
        gateterm_server::agent::store::init_hook_token(
            gateterm_server::agent::store::default_hook_token_path().as_deref(),
        );
        let cfg = ServerConfig::load(None).unwrap_or_default();
        let sup = Self::from_config(cfg);
        gateterm_server::cloud::notifier::spawn(
            sup.manager.clone(),
            sup.agent_sessions.clone(),
            sup.cloud.clone(),
        );
        sup
    }

    pub fn from_config(cfg: ServerConfig) -> Self {
        let window_size = cfg.window_size;
        let manager =
            SessionManager::with_clipboard(DEFAULT_BUFFER_CAP, window_size, cfg.clipboard);
        if cfg.clipboard.host_watch {
            gateterm_server::clipboard::start_host_watch(manager.clone());
        }
        let agent_sessions = Arc::new(gateterm_server::agent::store::AgentSessionStore::new());
        let cloud = gateterm_server::cloud::creds::SharedCreds::new(
            gateterm_cloud_client::credentials::default_path(),
        );
        Self {
            manager,
            launchers: Arc::new(gateterm_server::launcher::providers(&cfg.launchers)),
            agents: cfg.agents,
            agent_sessions,
            cloud,
            web_title: gateterm_server::config::SharedWebTitle::new(cfg.web_title),
            mcp: cfg.mcp,
            files: cfg.files,
            instances_dir: None,
            running: None,
        }
    }

    pub fn with_instances_dir(mut self, dir: PathBuf) -> Self {
        self.instances_dir = Some(dir);
        self
    }

    fn resolved_name(&self) -> String {
        ServerIdentity::resolve_name(self.mcp.name.as_deref(), self.web_title.get().as_deref())
    }

    pub async fn start(listen_str: &str, token: String) -> Result<Self> {
        let addr: SocketAddr = listen_str
            .parse()
            .unwrap_or_else(|_| "127.0.0.1:17683".parse().unwrap());
        let mut sup = Self::from_system_config();
        sup.start_or_rebind(addr, token).await?;
        Ok(sup)
    }

    pub fn manager(&self) -> &Arc<SessionManager> {
        &self.manager
    }

    pub fn listen_addr(&self) -> Option<SocketAddr> {
        self.running.as_ref().map(|r| r.listen)
    }

    pub fn base_url(&self) -> String {
        if let Some(addr) = self.listen_addr() {
            format!("http://{}:{}", display_host(addr.ip()), addr.port())
        } else {
            "http://127.0.0.1:17683".to_string()
        }
    }

    pub fn web_title(&self) -> Option<String> {
        self.web_title.get()
    }

    pub fn set_web_title(&self, title: Option<String>) {
        self.web_title.set(title);
        if let Some(discovery) = self.running.as_ref().and_then(|r| r.discovery.as_ref()) {
            discovery.update_name(self.resolved_name());
        }
    }

    pub fn agents_install_enabled(&self) -> bool {
        self.agents.install_enabled
    }

    fn current_app_state(&self) -> AppState {
        AppState {
            manager: self.manager.clone(),
            token: self.token().to_string(),
            launchers: self.launchers.clone(),
            listen_port: self.listen_addr().map(|a| a.port()).unwrap_or(17683),
            agents: self.agents,
            agent_sessions: self.agent_sessions.clone(),
            cloud: self.cloud.clone(),
            web_title: self.web_title.clone(),
            mcp: self.mcp.clone(),
            files: self.files.clone(),
            preview_tickets: Arc::new(gateterm_server::files::tickets::PreviewTicketStore::new()),
        }
    }

    pub fn save_sessions_snapshot(&self, path: &std::path::Path) -> Result<()> {
        let home = gateterm_server::agent::detect::DetectEnv::current_home();
        let snapshot = gateterm_server::session::persist::collect_snapshot(
            &self.manager,
            &self.agent_sessions,
            &home,
        );
        gateterm_server::session::persist::save_snapshot(path, &snapshot)
    }

    pub async fn restore_saved_sessions(&self, path: &std::path::Path) -> Vec<u64> {
        let state = self.current_app_state();
        gateterm_server::session::persist::take_and_restore_snapshot(path, &state).await
    }

    pub fn access_url(&self) -> String {
        let base = self.base_url();
        let tok = self.token();
        let title = self.web_title();
        format_embedded_access_url(&base, tok, title.as_deref())
    }

    pub fn token(&self) -> &str {
        self.running
            .as_ref()
            .map(|r| r.token.as_str())
            .unwrap_or("")
    }

    pub fn session_count(&self) -> usize {
        self.manager.list().len()
    }

    pub async fn start_or_rebind(
        &mut self,
        listen: SocketAddr,
        token: String,
    ) -> Result<SocketAddr> {
        ensure!(
            !token.trim().is_empty(),
            "Refusing to start embedded server with empty token"
        );
        let same_addr = self.running.as_ref().is_some_and(|r| r.listen == listen);
        let (listener, actual) = if same_addr {
            self.stop();
            let l = bind_with_retry(listen).await?;
            let actual = l
                .local_addr()
                .context("Failed to read local_addr of embedded listener")?;
            (l, actual)
        } else {
            let l = match TcpListener::bind(listen).await {
                Ok(l) => l,
                Err(first_err) => {
                    let fallback = SocketAddr::new(listen.ip(), 0);
                    TcpListener::bind(fallback)
                        .await
                        .with_context(|| format!("Failed to bind {listen}: {first_err}"))?
                }
            };
            let actual = l
                .local_addr()
                .context("Failed to read local_addr of embedded listener")?;
            self.stop();
            (l, actual)
        };
        self.manager.set_hook_port(actual.port());
        let state = AppState {
            manager: self.manager.clone(),
            token: token.clone(),
            launchers: self.launchers.clone(),
            listen_port: actual.port(),
            agents: self.agents,
            agent_sessions: self.agent_sessions.clone(),
            cloud: self.cloud.clone(),
            web_title: self.web_title.clone(),
            mcp: self.mcp.clone(),
            files: self.files.clone(),
            preview_tickets: Arc::new(gateterm_server::files::tickets::PreviewTicketStore::new()),
        };
        gateterm_server::agent::history::start_index(&state, false);
        let join = tokio::spawn(async move {
            if let Err(e) = serve(listener, state).await {
                tracing::error!(error = %e, "embedded gateterm-server exited");
            }
        });
        let port = actual.port();
        tokio::task::spawn_blocking(move || {
            let env = gateterm_server::agent::detect::DetectEnv::current();
            for w in gateterm_server::agent::startup_warnings(&env, port) {
                tracing::warn!("{w}");
            }
        });
        let instance_id = self.manager.instance_id().to_string();
        let name = self.resolved_name();
        let discovery = match self.instances_dir.clone() {
            Some(dir) => match InstanceRegistration::register_in(
                dir,
                InstanceKind::DesktopNative,
                instance_id,
                actual,
                token.clone(),
                name,
            ) {
                Ok(reg) => Some(reg),
                Err(err) => {
                    tracing::warn!(
                        error = %format!("{err:#}"),
                        "failed to register local gateterm instance"
                    );
                    None
                }
            },
            None => InstanceRegistration::register(
                InstanceKind::DesktopNative,
                instance_id,
                actual,
                token.clone(),
                name,
            ),
        };
        self.running = Some(RunningListener {
            listen: actual,
            token,
            join,
            discovery,
        });
        Ok(actual)
    }

    pub fn stop(&mut self) {
        if let Some(r) = self.running.take() {
            r.join.abort();
        }
    }

    pub fn shutdown_all(&mut self) {
        self.stop();
        let ids: Vec<u64> = self.manager.list().iter().map(|s| s.id).collect();
        for id in ids {
            self.manager.kill(id);
        }
    }
}

impl Drop for LocalServerSupervisor {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

async fn bind_with_retry(addr: SocketAddr) -> Result<TcpListener> {
    let mut last_err = None;
    for i in 0..BIND_RETRIES {
        match TcpListener::bind(addr).await {
            Ok(l) => return Ok(l),
            Err(e) => {
                last_err = Some(e);
                if i + 1 < BIND_RETRIES {
                    tokio::time::sleep(BIND_RETRY_INTERVAL).await;
                }
            }
        }
    }
    Err(last_err.unwrap()).with_context(|| format!("Could not bind {addr}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_embedded_access_url_handles_optional_title() {
        let no_title = format_embedded_access_url("http://127.0.0.1:17683", "tok+1", None);
        assert_eq!(no_title, "http://127.0.0.1:17683/#token=tok%2B1");

        let blank_title =
            format_embedded_access_url("http://127.0.0.1:17683", "tok+1", Some(" \r\n "));
        assert_eq!(blank_title, "http://127.0.0.1:17683/#token=tok%2B1");

        let with_title =
            format_embedded_access_url("http://127.0.0.1:17683", "tok+1", Some("Mac Studio"));
        assert_eq!(
            with_title,
            "http://127.0.0.1:17683/#token=tok%2B1&title=Mac+Studio"
        );

        let special_title = format_embedded_access_url(
            "http://127.0.0.1:17683",
            "tok+1",
            Some("  研发\n1号+a&b=#测试  "),
        );
        let parsed = url::Url::parse(&special_title).unwrap();
        let pairs: Vec<(String, String)> =
            url::form_urlencoded::parse(parsed.fragment().unwrap().as_bytes())
                .into_owned()
                .collect();
        assert_eq!(
            pairs,
            vec![
                ("token".to_string(), "tok+1".to_string()),
                ("title".to_string(), "研发 1号+a&b=#测试".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn save_and_restore_sessions_roundtrips_and_consumes_snapshot_once() {
        let dir = tempfile::tempdir().unwrap();
        let snap_path = dir.path().join("saved-sessions-desktop-native.json");

        let mut sup = LocalServerSupervisor::start("127.0.0.1:0", "test-tok-123".to_string())
            .await
            .unwrap();
        sup.set_web_title(Some("Dev Machine".to_string()));
        assert_eq!(sup.web_title().as_deref(), Some("Dev Machine"));

        #[cfg(windows)]
        let sleep_cmd = vec![
            "cmd.exe".to_string(),
            "/c".to_string(),
            "ping -n 30 127.0.0.1 > nul".to_string(),
        ];
        #[cfg(not(windows))]
        let sleep_cmd = vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            "sleep 30".to_string(),
        ];

        let s1 = sup
            .manager()
            .create(
                Some("Native Build".to_string()),
                Some(sleep_cmd),
                Some(dir.path().to_string_lossy().to_string()),
            )
            .unwrap();
        s1.set_manual_name(true);
        assert_eq!(s1.launch_snapshot().name, "Native Build");

        sup.save_sessions_snapshot(&snap_path).unwrap();
        assert!(snap_path.exists());
        sup.shutdown_all();

        let mut sup2 = LocalServerSupervisor::start("127.0.0.1:0", "test-tok-123".to_string())
            .await
            .unwrap();
        let restored = sup2.restore_saved_sessions(&snap_path).await;
        assert_eq!(restored.len(), 1);
        assert!(!snap_path.exists());

        let list = sup2.manager().list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Native Build");
        let restored_sess = sup2.manager().get(restored[0]).unwrap();
        assert!(restored_sess.launch_snapshot().manual_name);

        let restored_again = sup2.restore_saved_sessions(&snap_path).await;
        assert!(restored_again.is_empty());
        sup2.shutdown_all();
    }
}
