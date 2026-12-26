use std::fs;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};

pub const DISCOVERY_VERSION: u32 = 1;
pub const INSTANCES_DIR_ENV: &str = "GATETERM_INSTANCES_DIR";

static TEMP_NONCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstanceKind {
    #[serde(rename = "gateterm-server")]
    Server,
    #[serde(rename = "gateterm-desktop-web")]
    DesktopWeb,
    #[serde(rename = "gateterm-desktop-native")]
    DesktopNative,
}

impl InstanceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Server => "gateterm-server",
            Self::DesktopWeb => "gateterm-desktop-web",
            Self::DesktopNative => "gateterm-desktop-native",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceRecord {
    pub version: u32,
    pub instance_id: String,
    pub pid: u32,
    pub pid_started_at: u64,
    pub kind: InstanceKind,
    pub url: String,
    pub listen: String,
    pub port: u16,
    pub token: String,
    pub name: String,
    pub updated_at: u64,
}

pub struct InstanceRegistration {
    path: PathBuf,
    record: Mutex<InstanceRecord>,
    armed: AtomicBool,
}

impl InstanceRegistration {
    pub fn register(
        kind: InstanceKind,
        instance_id: String,
        listen: SocketAddr,
        token: String,
        name: String,
    ) -> Option<Self> {
        let dir = default_instances_dir()?;
        match Self::register_in(dir, kind, instance_id, listen, token, name) {
            Ok(reg) => Some(reg),
            Err(err) => {
                tracing::warn!(
                    error = %format!("{err:#}"),
                    "failed to register local gateterm instance"
                );
                None
            }
        }
    }

    pub fn register_in(
        dir: PathBuf,
        kind: InstanceKind,
        instance_id: String,
        listen: SocketAddr,
        token: String,
        name: String,
    ) -> Result<Self> {
        let record = InstanceRecord {
            version: DISCOVERY_VERSION,
            instance_id,
            pid: std::process::id(),
            pid_started_at: current_pid_started_at(),
            kind,
            url: connectable_url(listen),
            listen: listen.to_string(),
            port: listen.port(),
            token,
            name,
            updated_at: now_secs(),
        };
        let path = dir.join(format!("{}.json", record.instance_id));
        write_record_atomic(&dir, &path, &record)?;
        Ok(Self {
            path,
            record: Mutex::new(record),
            armed: AtomicBool::new(true),
        })
    }

    pub fn update_name(&self, name: String) {
        let mut guard = self.record.lock().unwrap_or_else(|e| e.into_inner());
        if !self.armed.load(Ordering::Acquire) {
            return;
        }
        guard.name = name;
        guard.updated_at = now_secs();
        let Some(dir) = self.path.parent() else {
            return;
        };
        if let Err(err) = write_record_atomic(dir, &self.path, &guard) {
            tracing::warn!(
                path = %self.path.display(),
                error = %format!("{err:#}"),
                "failed to update local instance discovery name"
            );
        }
    }

    pub fn disarm(&self) {
        let _guard = self.record.lock().unwrap_or_else(|e| e.into_inner());
        self.armed.store(false, Ordering::Release);
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for InstanceRegistration {
    fn drop(&mut self) {
        if self.armed.load(Ordering::Acquire) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub fn default_instances_dir() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var(INSTANCES_DIR_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    directories::ProjectDirs::from("", "", "gateterm")
        .map(|d| d.config_dir().join("instances"))
}

pub fn connectable_url(listen: SocketAddr) -> String {
    match listen {
        SocketAddr::V4(v4) => {
            if v4.ip().is_unspecified() {
                format!("http://127.0.0.1:{}", v4.port())
            } else {
                format!("http://{}:{}", v4.ip(), v4.port())
            }
        }
        SocketAddr::V6(v6) => {
            if v6.ip().is_unspecified() {
                format!("http://[::1]:{}", v6.port())
            } else {
                format!("http://[{}]:{}", v6.ip(), v6.port())
            }
        }
    }
}

pub fn discover_live_instances() -> Vec<InstanceRecord> {
    match default_instances_dir() {
        Some(dir) => discover_live_instances_in(&dir),
        None => Vec::new(),
    }
}

pub fn discover_live_instances_in(dir: &Path) -> Vec<InstanceRecord> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };

    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(record) = serde_json::from_str::<InstanceRecord>(&raw) else {
            continue;
        };
        if record.version != DISCOVERY_VERSION {
            continue;
        }
        candidates.push((path, record));
    }

    if candidates.is_empty() {
        return Vec::new();
    }

    let mut pids: Vec<Pid> = candidates.iter().map(|(_, r)| Pid::from_u32(r.pid)).collect();
    // Deduplicate PIDs: sysinfo's `refresh_processes_specifics(..., remove_dead_processes=true)`
    // toggles each PID's `updated` flag per slice entry, so duplicate PIDs would remove a live process.
    pids.sort_unstable();
    pids.dedup();
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::nothing().without_tasks(),
    );

    let mut live = Vec::with_capacity(candidates.len());
    for (path, record) in candidates {
        let alive = system.process(Pid::from_u32(record.pid)).is_some_and(|proc| {
            !matches!(proc.status(), ProcessStatus::Zombie | ProcessStatus::Dead)
                && (record.pid_started_at == 0 || proc.start_time() == record.pid_started_at)
        });
        if alive {
            live.push(record);
        } else {
            let _ = fs::remove_file(&path);
        }
    }

    live.sort_by(|a, b| (a.port, &a.instance_id).cmp(&(b.port, &b.instance_id)));
    live
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn current_pid_started_at() -> u64 {
    static STARTED_AT: OnceLock<u64> = OnceLock::new();
    *STARTED_AT.get_or_init(|| {
        let pid = Pid::from_u32(std::process::id());
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing().without_tasks(),
        );
        system.process(pid).map(|p| p.start_time()).unwrap_or(0)
    })
}

fn write_record_atomic(dir: &Path, target: &Path, record: &InstanceRecord) -> Result<()> {
    fs::create_dir_all(dir)
        .with_context(|| format!("failed to create instances directory {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).with_context(|| {
            format!(
                "failed to set permissions on instances directory {}",
                dir.display()
            )
        })?;
    }

    let nonce = TEMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        "{}.json.{}.{nonce}.tmp",
        record.instance_id,
        std::process::id()
    ));

    let write_res = (|| -> Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp)
            .with_context(|| format!("failed to open temp instance file {}", tmp.display()))?;
        let payload = serde_json::to_vec_pretty(record)?;
        file.write_all(&payload)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        return Err(err)
            .with_context(|| format!("failed to move instance file into {}", target.display()));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::net::SocketAddr;

    use super::*;

    #[test]
    fn connectable_url_handles_unspecified_loopback_and_specific_v4_v6() {
        assert_eq!(
            connectable_url("0.0.0.0:7683".parse::<SocketAddr>().unwrap()),
            "http://127.0.0.1:7683"
        );
        assert_eq!(
            connectable_url("127.0.0.1:17683".parse::<SocketAddr>().unwrap()),
            "http://127.0.0.1:17683"
        );
        assert_eq!(
            connectable_url("192.168.1.10:7683".parse::<SocketAddr>().unwrap()),
            "http://192.168.1.10:7683"
        );
        assert_eq!(
            connectable_url("[::]:7683".parse::<SocketAddr>().unwrap()),
            "http://[::1]:7683"
        );
        assert_eq!(
            connectable_url("[::1]:7683".parse::<SocketAddr>().unwrap()),
            "http://[::1]:7683"
        );
        assert_eq!(
            connectable_url("[fe80::1]:7683".parse::<SocketAddr>().unwrap()),
            "http://[fe80::1]:7683"
        );
    }

    #[test]
    fn registration_writes_updates_name_disarms_and_cleans_up_on_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("instances");
        let listen: SocketAddr = "0.0.0.0:7683".parse().unwrap();

        let reg = InstanceRegistration::register_in(
            dir.clone(),
            InstanceKind::Server,
            "inst-a".into(),
            listen,
            "tok-secret".into(),
            "initial".into(),
        )
        .unwrap();

        let expected_path = dir.join("inst-a.json");
        assert_eq!(reg.path(), expected_path.as_path());
        assert!(expected_path.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            let file_mode = fs::metadata(&expected_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }

        let raw = fs::read_to_string(&expected_path).unwrap();
        let rec: InstanceRecord = serde_json::from_str(&raw).unwrap();
        assert_eq!(rec.version, DISCOVERY_VERSION);
        assert_eq!(rec.instance_id, "inst-a");
        assert_eq!(rec.pid, std::process::id());
        assert!(rec.pid_started_at > 0, "expected non-zero pid_started_at");
        assert_eq!(rec.kind, InstanceKind::Server);
        assert_eq!(rec.url, "http://127.0.0.1:7683");
        assert_eq!(rec.listen, "0.0.0.0:7683");
        assert_eq!(rec.port, 7683);
        assert_eq!(rec.token, "tok-secret");
        assert_eq!(rec.name, "initial");

        reg.update_name("renamed".into());
        let updated: InstanceRecord =
            serde_json::from_str(&fs::read_to_string(&expected_path).unwrap()).unwrap();
        assert_eq!(updated.name, "renamed");
        assert_eq!(updated.instance_id, "inst-a");
        assert_eq!(updated.token, "tok-secret");

        drop(reg);
        assert!(!expected_path.exists());

        // Disarmed guard leaves file intact on drop (models safe rebind overwrite).
        let reg2 = InstanceRegistration::register_in(
            dir.clone(),
            InstanceKind::DesktopWeb,
            "inst-b".into(),
            "127.0.0.1:17683".parse().unwrap(),
            "tok-2".into(),
            "web".into(),
        )
        .unwrap();
        let path2 = reg2.path().to_path_buf();
        reg2.disarm();
        drop(reg2);
        assert!(path2.exists());
    }

    #[test]
    fn discover_prunes_dead_and_reused_pids_and_ignores_corrupt_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("instances");

        let live_guard = InstanceRegistration::register_in(
            dir.clone(),
            InstanceKind::DesktopNative,
            "live-1".into(),
            "127.0.0.1:17683".parse().unwrap(),
            "tok-live".into(),
            "native-box".into(),
        )
        .unwrap();

        let dead_record = InstanceRecord {
            version: DISCOVERY_VERSION,
            instance_id: "dead-1".into(),
            pid: u32::MAX / 2,
            pid_started_at: 12345,
            kind: InstanceKind::Server,
            url: "http://127.0.0.1:7683".into(),
            listen: "127.0.0.1:7683".into(),
            port: 7683,
            token: "tok-dead".into(),
            name: "dead".into(),
            updated_at: 1,
        };
        let dead_path = dir.join("dead-1.json");
        fs::write(&dead_path, serde_json::to_vec(&dead_record).unwrap()).unwrap();

        let reused_record = InstanceRecord {
            version: DISCOVERY_VERSION,
            instance_id: "reused-1".into(),
            pid: std::process::id(),
            pid_started_at: 1,
            kind: InstanceKind::Server,
            url: "http://127.0.0.1:7684".into(),
            listen: "127.0.0.1:7684".into(),
            port: 7684,
            token: "tok-reused".into(),
            name: "reused".into(),
            updated_at: 1,
        };
        let reused_path = dir.join("reused-1.json");
        fs::write(&reused_path, serde_json::to_vec(&reused_record).unwrap()).unwrap();

        let future_version_record = InstanceRecord {
            version: 99,
            instance_id: "future-1".into(),
            pid: std::process::id(),
            pid_started_at: 0,
            kind: InstanceKind::Server,
            url: "http://127.0.0.1:7685".into(),
            listen: "127.0.0.1:7685".into(),
            port: 7685,
            token: "tok-future".into(),
            name: "future".into(),
            updated_at: 1,
        };
        let future_path = dir.join("future-1.json");
        fs::write(
            &future_path,
            serde_json::to_vec(&future_version_record).unwrap(),
        )
        .unwrap();

        let bad_path = dir.join("bad.json");
        fs::write(&bad_path, "{not json").unwrap();

        let tmp_file = dir.join("live-1.json.999.0.tmp");
        fs::write(&tmp_file, "partial").unwrap();

        let found = discover_live_instances_in(&dir);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].instance_id, "live-1");
        assert_eq!(found[0].kind, InstanceKind::DesktopNative);
        assert_eq!(found[0].token, "tok-live");

        assert!(!dead_path.exists(), "dead PID record should be pruned");
        assert!(
            !reused_path.exists(),
            "reused PID record (mismatched pid_started_at) should be pruned"
        );
        assert!(bad_path.exists(), "corrupt file should be ignored without failing");
        assert!(future_path.exists(), "unsupported version should be ignored");

        drop(live_guard);
    }

    #[test]
    fn discover_sorts_live_instances_by_port_then_instance_id_and_serializes_kind() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("instances");

        let g_high = InstanceRegistration::register_in(
            dir.clone(),
            InstanceKind::DesktopWeb,
            "b-inst".into(),
            "127.0.0.1:17683".parse().unwrap(),
            "t1".into(),
            "n1".into(),
        )
        .unwrap();
        let g_low_b = InstanceRegistration::register_in(
            dir.clone(),
            InstanceKind::Server,
            "b-inst-low".into(),
            "127.0.0.1:7683".parse().unwrap(),
            "t2".into(),
            "n2".into(),
        )
        .unwrap();
        let g_low_a = InstanceRegistration::register_in(
            dir.clone(),
            InstanceKind::DesktopNative,
            "a-inst-low".into(),
            "127.0.0.1:7683".parse().unwrap(),
            "t3".into(),
            "n3".into(),
        )
        .unwrap();

        let found = discover_live_instances_in(&dir);
        let order: Vec<(u16, &str)> = found
            .iter()
            .map(|r| (r.port, r.instance_id.as_str()))
            .collect();
        assert_eq!(
            order,
            vec![
                (7683, "a-inst-low"),
                (7683, "b-inst-low"),
                (17683, "b-inst"),
            ]
        );

        assert_eq!(InstanceKind::Server.as_str(), "gateterm-server");
        assert_eq!(InstanceKind::DesktopWeb.as_str(), "gateterm-desktop-web");
        assert_eq!(
            InstanceKind::DesktopNative.as_str(),
            "gateterm-desktop-native"
        );
        assert_eq!(
            serde_json::to_string(&InstanceKind::DesktopNative).unwrap(),
            "\"gateterm-desktop-native\""
        );

        drop((g_high, g_low_b, g_low_a));
    }

    #[test]
    fn disarm_fences_in_flight_writes_and_blocks_subsequent_update_name() {
        use std::sync::{mpsc, Arc};
        use std::time::Duration;

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("instances");
        let old_reg = Arc::new(
            InstanceRegistration::register_in(
                dir.clone(),
                InstanceKind::DesktopWeb,
                "same-id".into(),
                "127.0.0.1:7683".parse().unwrap(),
                "tok-old".into(),
                "old-name".into(),
            )
            .unwrap(),
        );

        // Hold `record` mutex to model an in-flight `update_name()` write; `disarm()` must block until released.
        let in_flight_lock = old_reg.record.lock().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let reg_for_thread = Arc::clone(&old_reg);
        let handle = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            reg_for_thread.disarm();
            done_tx.send(()).unwrap();
        });

        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            done_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "disarm() must wait for any in-flight record write to finish"
        );
        drop(in_flight_lock);
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        handle.join().unwrap();

        // Rebind at the same `<instance_id>.json` path; late `update_name()` / drop on old guard must not clobber it.
        let new_reg = InstanceRegistration::register_in(
            dir.clone(),
            InstanceKind::DesktopWeb,
            "same-id".into(),
            "127.0.0.1:17684".parse().unwrap(),
            "tok-new".into(),
            "rebound-name".into(),
        )
        .unwrap();

        old_reg.update_name("stale-name".into());
        drop(old_reg);

        let rec: InstanceRecord =
            serde_json::from_str(&fs::read_to_string(new_reg.path()).unwrap()).unwrap();
        assert_eq!(rec.port, 17684);
        assert_eq!(rec.token, "tok-new");
        assert_eq!(rec.name, "rebound-name");

        drop(new_reg);
    }
}
