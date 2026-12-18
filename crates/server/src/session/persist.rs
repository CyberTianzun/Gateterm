//! 桌面宿主退出时的单次会话快照保存与下次启动恢复引擎。
//!
//! 统一在 `crates/server` 实现,供 `desktop-web` 与 `desktop-native` 共用:
//! - 普通终端:恢复启动命令(`Launch.command`)、工作目录(`cwd`)、会话名与手动重命名锁(`manual_name`)。
//! - 已挂载 Hook 的 Agent:通过 `AgentAdapter::resume_spec()` 与 `history::build_resume_command`
//!   在原工作目录直接拉起恢复进程并预热 `AgentSessionStore`,零硬编码 Agent ID;
//!   若原目录被删或 CLI 已卸载,自动优雅降级为普通终端恢复,绝不丢 Tab。
//! - 单次消费(One-Shot):启动读取后立即删除快照文件,即使 JSON 损坏也不会卡死或重复刷出幽灵会话。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::agent::detect::DetectEnv;
use crate::agent::store::{AgentSessionStore, Update};
use crate::app::AppState;

use super::manager::SessionManager;

pub const SNAPSHOT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSessionsFile {
    pub version: u32,
    pub saved_at: u64,
    pub sessions: Vec<SavedSession>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SavedSession {
    Terminal {
        name: String,
        #[serde(default)]
        manual_name: bool,
        #[serde(default)]
        command: Option<Vec<String>>,
        #[serde(default)]
        cwd: Option<String>,
    },
    Agent {
        name: String,
        #[serde(default)]
        manual_name: bool,
        agent_id: String,
        agent_session_id: String,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        transcript: Option<String>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        fallback_command: Option<Vec<String>>,
    },
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn non_empty_trimmed(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// 返回指定桌面宿主在 Gateterm 配置目录下的隔离快照文件路径,例如
/// `saved-sessions-desktop-web.json` 或 `saved-sessions-desktop-native.json`。
pub fn default_snapshot_path(app_slug: &str) -> Option<PathBuf> {
    let slug: String = app_slug
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if slug.is_empty() {
        return None;
    }
    directories::ProjectDirs::from("", "", "gateterm")
        .map(|d| d.config_dir().join(format!("saved-sessions-{slug}.json")))
}

/// 按会话 ID 升序采集所有仍存活的会话快照。
pub fn collect_snapshot(
    manager: &SessionManager,
    agent_sessions: &AgentSessionStore,
    home: &Path,
) -> SavedSessionsFile {
    let mut sessions = Vec::new();
    for session in manager.list_sessions() {
        if session.has_exited() {
            continue;
        }
        let pty = session.launch_snapshot();
        if let Some(agent) = agent_sessions.active_agent_snapshot_for_session(session.id)
            && let Some(adapter) = crate::agent::find(&agent.agent_id)
            && adapter.resume_spec().is_some()
        {
            let cwd = agent
                .cwd
                .as_deref()
                .and_then(non_empty_trimmed)
                .or_else(|| pty.cwd.clone());
            let transcript = agent
                .transcript
                .as_deref()
                .and_then(non_empty_trimmed)
                .or_else(|| {
                    adapter
                        .locate_transcript(home, &agent.agent_session_id)
                        .map(|p| p.to_string_lossy().into_owned())
                });
            sessions.push(SavedSession::Agent {
                name: pty.name,
                manual_name: pty.manual_name,
                agent_id: agent.agent_id,
                agent_session_id: agent.agent_session_id,
                cwd,
                transcript,
                title: agent.title,
                fallback_command: pty.launch_command,
            });
        } else {
            sessions.push(SavedSession::Terminal {
                name: pty.name,
                manual_name: pty.manual_name,
                command: pty.launch_command,
                cwd: pty.cwd,
            });
        }
    }
    SavedSessionsFile {
        version: SNAPSHOT_VERSION,
        saved_at: now_secs(),
        sessions,
    }
}

/// 原子保存会话快照;当快照中无活跃会话时顺手清理旧文件。
pub fn save_snapshot(path: &Path, snapshot: &SavedSessionsFile) -> Result<()> {
    if snapshot.sessions.is_empty() {
        clear_snapshot(path);
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)
            .with_context(|| format!("failed to create snapshot directory {}", dir.display()))?;
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp);
    {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp)
            .with_context(|| format!("failed to open temp snapshot {}", tmp.display()))?;
        let payload = serde_json::to_vec_pretty(snapshot)?;
        file.write_all(&payload)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path)
        .with_context(|| format!("failed to move snapshot into {}", path.display()))?;
    Ok(())
}

/// 清理已有的快照文件(用户选择「直接退出」或无会话退出时调用)。
pub fn clear_snapshot(path: &Path) {
    let _ = fs::remove_file(path);
}

/// 单次消费并恢复保存的会话,返回成功恢复的会话 ID 列表(与原顺序一致)。
pub async fn take_and_restore_snapshot(path: &Path, state: &AppState) -> Vec<u64> {
    if !path.exists() {
        return Vec::new();
    }
    let env = match tokio::task::spawn_blocking(DetectEnv::current).await {
        Ok(env) => env,
        Err(err) => {
            tracing::warn!(error = %err, "failed to probe environment for session restore");
            clear_snapshot(path);
            return Vec::new();
        }
    };
    take_and_restore_snapshot_with_env(path, state, env).await
}

/// 使用指定 `DetectEnv` 单次消费并恢复保存的会话(供确定性测试与启动恢复共用)。
pub async fn take_and_restore_snapshot_with_env(
    path: &Path,
    state: &AppState,
    env: DetectEnv,
) -> Vec<u64> {
    let raw = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "failed to read saved sessions snapshot");
            clear_snapshot(path);
            return Vec::new();
        }
    };
    // 严格单次消费:一旦读入内存就立即删掉文件,杜绝异常/坏数据导致每次重启无限重放
    clear_snapshot(path);

    let parsed: SavedSessionsFile = match serde_json::from_str(&raw) {
        Ok(doc) => doc,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "corrupt saved sessions snapshot discarded");
            return Vec::new();
        }
    };
    if parsed.version != SNAPSHOT_VERSION {
        tracing::warn!(
            path = %path.display(),
            version = parsed.version,
            expected = SNAPSHOT_VERSION,
            "unsupported saved sessions snapshot version; discarding"
        );
        return Vec::new();
    }

    let mut restored_ids = Vec::with_capacity(parsed.sessions.len());
    for entry in parsed.sessions {
        match entry {
            SavedSession::Terminal {
                name,
                manual_name,
                command,
                cwd,
            } => {
                if let Some(id) =
                    spawn_plain_terminal(&state.manager, name, manual_name, command, cwd).await
                {
                    restored_ids.push(id);
                }
            }
            SavedSession::Agent {
                name,
                manual_name,
                agent_id,
                agent_session_id,
                cwd,
                transcript,
                title,
                fallback_command,
            } => {
                let transcript_path = transcript.as_deref().map(Path::new);
                match crate::agent::history::build_resume_command(
                    &agent_id,
                    &agent_session_id,
                    cwd.as_deref(),
                    transcript_path,
                    &env,
                ) {
                    Ok(resume_cmd) => {
                        let manager = state.manager.clone();
                        let tab_name = non_empty_trimmed(&name);
                        let spawn_cwd = cwd.clone();
                        let spawned = tokio::task::spawn_blocking(move || {
                            manager.create(tab_name, Some(resume_cmd), spawn_cwd)
                        })
                        .await;
                        match spawned {
                            Ok(Ok(session)) => {
                                session.set_launch_command(fallback_command);
                                if manual_name {
                                    session.set_manual_name(true);
                                }
                                state
                                    .agent_sessions
                                    .history
                                    .lock()
                                    .unwrap()
                                    .launched
                                    .insert(
                                        (agent_id.clone(), agent_session_id.clone()),
                                        session.id,
                                    );
                                let clean_full = crate::agent::find(&agent_id)
                                    .and_then(|adapter| {
                                        title.as_deref().and_then(|raw_title| {
                                            crate::agent::title::clean_title(
                                                raw_title,
                                                crate::agent::title::TitleRank::FirstPrompt,
                                                adapter,
                                            )
                                        })
                                    })
                                    .or(title);
                                let snapshot = state.agent_sessions.apply(
                                    &agent_id,
                                    &agent_session_id,
                                    Some(session.id),
                                    Update {
                                        cwd,
                                        title: clean_full.clone(),
                                        transcript,
                                        ..Default::default()
                                    },
                                );
                                if !manual_name
                                    && let Some(full_title) = clean_full
                                {
                                    state.agent_sessions.seed_auto_title(
                                        session.id,
                                        &agent_id,
                                        &agent_session_id,
                                        full_title,
                                        crate::agent::title::TitleRank::FirstPrompt,
                                    );
                                }
                                state.manager.publish(snapshot.to_msg());
                                crate::agent::title::ensure_osc_watcher(state, session.id);
                                if let Some(adapter) = crate::agent::find(&agent_id) {
                                    crate::agent::process::watch_agent(
                                        state,
                                        adapter,
                                        &snapshot,
                                        "SessionStart",
                                    )
                                    .await;
                                }
                                restored_ids.push(session.id);
                            }
                            Ok(Err(e)) => {
                                tracing::warn!(
                                    %agent_id,
                                    %agent_session_id,
                                    error = %e,
                                    "agent resume spawn failed; falling back to plain terminal"
                                );
                                if let Some(id) = spawn_plain_terminal(
                                    &state.manager,
                                    name,
                                    manual_name,
                                    fallback_command,
                                    cwd,
                                )
                                .await
                                {
                                    restored_ids.push(id);
                                }
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "blocking task failed during agent restore");
                            }
                        }
                    }
                    Err(reason) => {
                        tracing::warn!(
                            %agent_id,
                            %agent_session_id,
                            reason,
                            "cannot resume agent session; degrading to plain terminal"
                        );
                        if let Some(id) = spawn_plain_terminal(
                            &state.manager,
                            name,
                            manual_name,
                            fallback_command,
                            cwd,
                        )
                        .await
                        {
                            restored_ids.push(id);
                        }
                    }
                }
            }
        }
    }
    restored_ids
}

async fn spawn_plain_terminal(
    manager: & std::sync::Arc<SessionManager>,
    name: String,
    manual_name: bool,
    command: Option<Vec<String>>,
    cwd: Option<String>,
) -> Option<u64> {
    let mgr = manager.clone();
    let tab_name = non_empty_trimmed(&name);
    match tokio::task::spawn_blocking(move || mgr.create(tab_name, command, cwd)).await {
        Ok(Ok(session)) => {
            if manual_name {
                session.set_manual_name(true);
            }
            Some(session.id)
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "failed to restore plain terminal session");
            None
        }
        Err(e) => {
            tracing::warn!(error = %e, "blocking spawn task failed for terminal restore");
            None
        }
    }
}
