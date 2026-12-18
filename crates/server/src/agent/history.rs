//! Host-owned history discovery. Clients send agent/session identities, never paths or commands.
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::detect::{self, DetectEnv};
use super::transcript::{Block, Role};
use crate::app::{AppState, bearer_ok};

pub const MAX_SESSIONS: usize = 1000;
const MAX_VISITS: usize = 20_000;
// Agent bootstrap instructions can exceed 32 KiB before the first real user prompt.
// Sampling remains bounded per file and runs only in the background indexer.
const HEAD_BYTES: u64 = 512 * 1024;
const TAIL_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    pub agent_id: String,
    pub agent_name: String,
    pub agent_session_id: String,
    pub title: String,
    pub description: Option<String>,
    pub model: Option<String>,
    pub cwd: Option<String>,
    pub updated_at: u64,
    pub terminal_session: Option<u64>,
    pub can_resume: bool,
    pub unavailable_reason: Option<String>,
    #[serde(skip)]
    pub(crate) has_explicit_title: bool,
    #[serde(skip)]
    path: PathBuf,
}

#[derive(Default)]
pub struct Catalog {
    refreshed: Option<Instant>,
    indexing: bool,
    failed: bool,
    pub(crate) entries: Vec<Entry>,
    truncated: bool,
    skipped: usize,
    pub(crate) launched: HashMap<(String, String), u64>,
    agents: Vec<Value>,
}

/// 单个 Agent 声明的历史会话扫描根目录与最大递归深度。
#[derive(Debug, Clone)]
pub struct HistoryRoot {
    pub path: PathBuf,
    pub max_depth: usize,
}

/// 采样历史会话记录时累积的元数据。
#[derive(Debug, Default)]
pub struct RowMeta {
    pub id: Option<String>,
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub first_prompt: Option<String>,
    pub description: Option<String>,
    pub model: Option<String>,
    pub sidechain: bool,
}

/// 恢复历史会话时传给 CLI 的目标参数类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeTarget {
    SessionId,
    TranscriptPath,
}

/// 恢复历史会话时使用的 CLI 命令规格。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResumeSpec {
    pub cli: &'static str,
    pub flag: &'static str,
    pub target: ResumeTarget,
}

struct Candidate {
    adapter: &'static dyn super::AgentAdapter,
    path: PathBuf,
    modified: u64,
}

fn collect(
    adapter: &'static dyn super::AgentAdapter,
    dir: &Path,
    depth: usize,
    visits: &mut usize,
    files: &mut Vec<Candidate>,
    truncated: &mut bool,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for item in entries.flatten() {
        if *visits >= MAX_VISITS {
            *truncated = true;
            return;
        }
        *visits += 1;
        let Ok(kind) = item.file_type() else { continue };
        let path = item.path();
        // Never follow directory or file symlinks out of the known agent stores.
        if kind.is_dir() && depth > 0 {
            collect(adapter, &path, depth - 1, visits, files, truncated);
        } else if kind.is_file() && path.extension().is_some_and(|e| e == "jsonl") {
            let name = item.file_name();
            let name = name.to_string_lossy();
            if !adapter.accept_history_file(&name) {
                continue;
            }
            let modified = item
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            files.push(Candidate {
                adapter,
                path,
                modified,
            });
        }
    }
}

fn safe_id(id: &str) -> bool {
    id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.len() <= 160
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

pub(crate) fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
}

pub(crate) fn short(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(240)
        .collect()
}

pub(crate) fn prompt_body(value: &str) -> Option<&str> {
    let value = value.trim();
    // Harness context is sometimes stored with role=user. It is not a session title.
    if value.starts_with("# AGENTS.md instructions")
        || value.starts_with("<environment_context>")
        || value.starts_with("<permissions instructions>")
        || value.starts_with("<developer_instructions>")
        || value.starts_with("<system-reminder>")
        || value.starts_with("<local-command-caveat>")
        || value.starts_with("<command-name>")
        || value.starts_with("This session is being continued from a previous conversation")
    {
        return None;
    }
    let value = value
        .split_once("## My request for Codex:")
        .map_or(value, |(_, p)| p)
        .trim();
    (!value.is_empty()).then_some(value)
}

pub(crate) fn prompt(value: &str) -> Option<String> {
    let value = short(prompt_body(value)?);
    (!value.is_empty()).then_some(value)
}

pub(crate) fn model_name(value: &Value) -> Option<String> {
    text(value, "model")
        .or_else(|| text(value, "modelId"))
        .or_else(|| value.get("model").and_then(|m| text(m, "id")))
        .map(|s| short(&s))
}

pub(crate) fn sample(path: &Path) -> std::io::Result<String> {
    sample_with_limits(path, HEAD_BYTES, TAIL_BYTES)
}

pub(crate) fn sample_with_limits(
    path: &Path,
    head_bytes: u64,
    tail_bytes: u64,
) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut head = Vec::new();
    (&mut file).take(head_bytes).read_to_end(&mut head)?;
    if len > head_bytes {
        // Discard the partial head/tail lines instead of parsing fragments as records.
        if let Some(end) = head.iter().rposition(|&b| b == b'\n') {
            head.truncate(end + 1);
        }
        let start = head_bytes.max(len.saturating_sub(tail_bytes));
        file.seek(SeekFrom::Start(start))?;
        let mut tail = Vec::new();
        file.take(tail_bytes).read_to_end(&mut tail)?;
        if start == 0 {
            head.extend_from_slice(&tail);
        } else if let Some(begin) = tail.iter().position(|&b| b == b'\n') {
            head.extend_from_slice(&tail[begin + 1..]);
        }
    }
    Ok(String::from_utf8_lossy(&head).into_owned())
}

fn parse(candidate: Candidate, env: &DetectEnv) -> Option<Entry> {
    let adapter = candidate.adapter;
    let source = sample(&candidate.path).ok()?;
    let mut meta = RowMeta::default();
    let mut valid_json = false;
    for line in source.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        valid_json = true;
        meta.sidechain |= row.get("isSidechain").and_then(Value::as_bool) == Some(true);
        meta.cwd = meta.cwd.or_else(|| text(&row, "cwd"));
        adapter.inspect_history_row(&row, &mut meta);
        // Parse each sampled record once into the shared message shape. Retain only
        // bounded summaries, never transcript bodies in the catalog.
        for message in adapter.parse_transcript(line, 0) {
            let joined = message
                .blocks
                .into_iter()
                .filter_map(|b| match b {
                    Block::Text { text } => Some(text),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(" ");
            if let Some(value) = prompt(&joined) {
                if message.role == Role::User && meta.first_prompt.is_none() {
                    meta.first_prompt = Some(value.clone());
                }
                if message.role != Role::System {
                    meta.description = Some(value);
                }
            }
        }
    }
    if meta.sidechain || !valid_json {
        return None;
    }
    adapter.finalize_history_entry(&candidate.path, &mut meta);
    if meta.sidechain {
        return None;
    }
    let id = meta.id?;
    if !safe_id(&id) {
        return None;
    }
    let has_explicit_title = meta.title.as_deref().is_some_and(|s| !short(s).is_empty());
    let title = meta
        .title
        .or(meta.first_prompt)
        .map(|s| short(&s))
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    let mut entry = Entry {
        agent_id: adapter.id().into(),
        agent_name: adapter.name().into(),
        agent_session_id: id,
        title,
        description: meta.description,
        model: meta.model,
        cwd: meta.cwd,
        updated_at: candidate.modified,
        terminal_session: None,
        can_resume: false,
        unavailable_reason: None,
        has_explicit_title,
        path: candidate.path,
    };
    entry.unavailable_reason = resume_command(&entry, env).err().map(str::to_string);
    entry.can_resume = entry.unavailable_reason.is_none();
    Some(entry)
}

pub fn scan(env: &DetectEnv) -> Catalog {
    let mut files = Vec::new();
    let mut visits = 0;
    let mut truncated = false;
    for &adapter in super::registry() {
        for root in adapter.history_roots(&env.home) {
            collect(
                adapter,
                &root.path,
                root.max_depth,
                &mut visits,
                &mut files,
                &mut truncated,
            );
        }
    }
    files.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    let mut seen = HashSet::new();
    let agents = super::registry()
        .iter()
        .map(|a| {
            serde_json::json!({
                "id": a.id(), "name": a.name(), "installed": a.detect(env).installed,
            })
        })
        .collect();
    let mut catalog = Catalog {
        refreshed: Some(Instant::now()),
        truncated,
        agents,
        ..Default::default()
    };
    for file in files {
        match parse(file, env) {
            Some(entry)
                if seen.insert((entry.agent_id.clone(), entry.agent_session_id.clone())) =>
            {
                if catalog.entries.len() == MAX_SESSIONS {
                    catalog.truncated = true;
                    break;
                }
                catalog.entries.push(entry)
            }
            Some(_) => {}
            None => catalog.skipped += 1,
        }
    }
    for &adapter in super::registry() {
        adapter.enrich_history_catalog(&env.home, &mut catalog.entries);
    }
    for entry in &mut catalog.entries {
        entry.unavailable_reason = resume_command(entry, env).err().map(str::to_string);
        entry.can_resume = entry.unavailable_reason.is_none();
    }
    catalog
}

pub(crate) fn build_resume_command(
    agent_id: &str,
    agent_session_id: &str,
    cwd: Option<&str>,
    transcript_path: Option<&Path>,
    env: &DetectEnv,
) -> Result<Vec<String>, &'static str> {
    if !safe_id(agent_session_id) {
        return Err("not-found");
    }
    let spec = super::find(agent_id)
        .and_then(|a| a.resume_spec())
        .ok_or("unsupported-agent")?;
    let cwd = cwd
        .filter(|p| Path::new(p).is_dir())
        .ok_or("missing-directory")?;
    if cwd.is_empty() {
        return Err("missing-directory");
    }
    let executable = detect::on_path(env, spec.cli).ok_or("missing-cli")?;
    let target = match spec.target {
        ResumeTarget::SessionId => agent_session_id.to_string(),
        ResumeTarget::TranscriptPath => transcript_path
            .filter(|p| p.is_file())
            .ok_or("not-found")?
            .to_string_lossy()
            .into_owned(),
    };
    let command = vec![
        executable.to_string_lossy().into_owned(),
        spec.flag.into(),
        target,
    ];
    // npm's Windows .cmd launchers need an interpreter. Quote each argument as a literal.
    #[cfg(windows)]
    if executable
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
    {
        let quoted = command
            .iter()
            .map(|s| format!("'{}'", s.replace('\'', "''")))
            .collect::<Vec<_>>()
            .join(" ");
        return Ok(vec![
            "powershell.exe".into(),
            "-NoLogo".into(),
            "-NoProfile".into(),
            "-Command".into(),
            format!("& {quoted}"),
        ]);
    }
    Ok(command)
}

fn resume_command(entry: &Entry, env: &DetectEnv) -> Result<Vec<String>, &'static str> {
    build_resume_command(
        &entry.agent_id,
        &entry.agent_session_id,
        entry.cwd.as_deref(),
        Some(&entry.path),
        env,
    )
}

/// Start one background scan; reads keep using the previous immutable index until it is ready.
pub fn start_index(state: &AppState, refresh: bool) {
    start_index_with(state, refresh, move || {
        if refresh {
            DetectEnv::current_refreshed()
        } else {
            DetectEnv::current()
        }
    });
}

#[cfg(test)]
fn start_index_with_env(state: &AppState, refresh: bool, env: DetectEnv) {
    start_index_with(state, refresh, move || env);
}

fn start_index_with<F>(state: &AppState, refresh: bool, resolve_env: F)
where
    F: FnOnce() -> DetectEnv + Send + 'static,
{
    if !state.agents.transcript_enabled {
        return;
    }
    let store = state.agent_sessions.clone();
    {
        let mut cache = store.history.lock().unwrap();
        if cache.indexing || (!refresh && (cache.refreshed.is_some() || cache.failed)) {
            return;
        }
        cache.indexing = true;
        cache.failed = false;
    }
    tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(move || {
            let env = resolve_env();
            scan(&env)
        })
        .await;
        let mut cache = store.history.lock().unwrap();
        match result {
            Ok(mut next) => {
                next.launched = std::mem::take(&mut cache.launched);
                *cache = next;
            }
            Err(error) => {
                tracing::error!(%error, "history indexing failed");
                cache.indexing = false;
                cache.failed = true;
            }
        }
    });
}

fn live_session(state: &AppState, entry: &Entry) -> Option<u64> {
    let live = |id| state.manager.get(id).is_some_and(|s| !s.has_exited());
    let current = state
        .agent_sessions
        .snapshot(&entry.agent_id, &entry.agent_session_id)
        .and_then(|s| s.session)
        .filter(|&id| live(id));
    if current.is_some() {
        return current;
    }
    let remembered = state
        .agent_sessions
        .history
        .lock()
        .unwrap()
        .launched
        .get(&(entry.agent_id.clone(), entry.agent_session_id.clone()))
        .copied();
    remembered.filter(|&id| {
        live(id)
            && !state.agent_sessions.list().iter().any(|s| {
                s.session == Some(id)
                    && s.agent_id == entry.agent_id
                    && s.agent_session_id != entry.agent_session_id
            })
    })
}

fn error(code: StatusCode, reason: &str) -> Response {
    (code, Json(serde_json::json!({ "error": reason }))).into_response()
}

fn guard(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    if !bearer_ok(headers, &state.token) {
        return Some(error(StatusCode::UNAUTHORIZED, "unauthorized"));
    }
    if !state.agents.transcript_enabled {
        return Some(error(StatusCode::FORBIDDEN, "disabled"));
    }
    None
}

#[derive(Default, Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    pub offset: usize,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub q: String,
    #[serde(default)]
    pub agent_id: String,
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub refresh: bool,
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> Response {
    if let Some(response) = guard(&state, &headers) {
        return response;
    }
    start_index(&state, q.refresh);
    let query = q.q.trim().to_lowercase();
    let matches = |e: &&Entry| {
        (q.agent_id.is_empty() || e.agent_id == q.agent_id)
            && (q.workspace.is_empty() || e.cwd.as_deref() == Some(q.workspace.as_str()))
            && (query.is_empty()
                || format!(
                    "{} {} {} {} {} {}",
                    e.agent_name,
                    e.title,
                    e.cwd.as_deref().unwrap_or_default(),
                    e.agent_session_id,
                    e.description.as_deref().unwrap_or_default(),
                    e.model.as_deref().unwrap_or_default()
                )
                .to_lowercase()
                .contains(&query))
    };
    let limit = q.limit.unwrap_or(50).clamp(1, 100);
    // Clone only the requested page, not all indexed sessions or conversation bodies.
    let (mut page, total, agents, workspaces, truncated, skipped, indexing) = {
        let cache = state.agent_sessions.history.lock().unwrap();
        if cache.failed && cache.refreshed.is_none() {
            return error(StatusCode::INTERNAL_SERVER_ERROR, "unreadable");
        }
        let total = cache.entries.iter().filter(matches).count();
        let mut workspaces: Vec<_> = cache
            .entries
            .iter()
            .filter(|e| q.agent_id.is_empty() || e.agent_id == q.agent_id)
            .filter_map(|e| e.cwd.clone())
            .collect();
        workspaces.sort();
        workspaces.dedup();
        let page: Vec<_> = cache
            .entries
            .iter()
            .filter(matches)
            .skip(q.offset)
            .take(limit)
            .cloned()
            .collect();
        (
            page,
            total,
            cache.agents.clone(),
            workspaces,
            cache.truncated,
            cache.skipped,
            cache.indexing,
        )
    };
    for entry in &mut page {
        entry.terminal_session = live_session(&state, entry);
    }
    Json(serde_json::json!({ "sessions": page, "total": total, "agents": agents, "workspaces": workspaces,
        "next_offset": (q.offset.saturating_add(limit) < total).then_some(q.offset.saturating_add(limit)),
        "truncated": truncated, "skipped": skipped, "indexing": indexing, "max_sessions": MAX_SESSIONS })).into_response()
}

#[derive(Clone, Deserialize)]
pub struct Key {
    pub agent_id: String,
    pub agent_session_id: String,
}

#[derive(Clone, Deserialize)]
pub struct HistoryMessagesQuery {
    pub agent_id: String,
    pub agent_session_id: String,
    #[serde(default)]
    pub before: Option<String>,
}

fn find_entry(state: &AppState, key: &Key) -> Option<Entry> {
    state
        .agent_sessions
        .history
        .lock()
        .unwrap()
        .entries
        .iter()
        .find(|e| e.agent_id == key.agent_id && e.agent_session_id == key.agent_session_id)
        .cloned()
}

pub async fn messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HistoryMessagesQuery>,
) -> Response {
    if let Some(response) = guard(&state, &headers) {
        return response;
    }
    let key = Key {
        agent_id: query.agent_id,
        agent_session_id: query.agent_session_id,
    };
    let Some(entry) = find_entry(&state, &key) else {
        return error(StatusCode::NOT_FOUND, "not-found");
    };
    let Some(adapter) = super::find(&entry.agent_id) else {
        return error(StatusCode::NOT_FOUND, "not-found");
    };
    let before = query.before.filter(|s| !s.is_empty());
    match tokio::task::spawn_blocking(move || {
        let parse = |t: &str, b: u64| adapter.parse_transcript(t, b);
        if let Some(before) = before.as_deref() {
            super::transcript::read_older_window(&entry.path, before, &parse)
        } else {
            super::transcript::read_window(&entry.path, None, &parse)
        }
    })
    .await
    {
        Ok(Ok(window)) => {
            let mut body = serde_json::to_value(window).unwrap_or_default();
            body["source"] = Value::String("transcript".into());
            Json(body).into_response()
        }
        _ => error(StatusCode::CONFLICT, "unreadable"),
    }
}

pub async fn open(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(key): Json<Key>,
) -> Response {
    if let Some(response) = guard(&state, &headers) {
        return response;
    }
    let env = match tokio::task::spawn_blocking(DetectEnv::current).await {
        Ok(env) => env,
        Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "spawn-failed"),
    };
    open_with_env(state, headers, key, env).await
}

async fn open_with_env(state: AppState, headers: HeaderMap, key: Key, env: DetectEnv) -> Response {
    if let Some(response) = guard(&state, &headers) {
        return response;
    }
    // Serialize the live check and spawn across clients, including the time before hooks arrive.
    let _opening = state.agent_sessions.history_open.lock().await;
    // A live terminal can still be opened after its transcript has been removed.
    if let Some(session) = state
        .agent_sessions
        .snapshot(&key.agent_id, &key.agent_session_id)
        .and_then(|s| s.session)
        .and_then(|id| state.manager.get(id))
        .filter(|s| !s.has_exited())
    {
        return Json(serde_json::json!({ "session": session.info(), "reused": true }))
            .into_response();
    }
    let Some(entry) = find_entry(&state, &key) else {
        return error(StatusCode::NOT_FOUND, "not-found");
    };
    if let Some(session) = live_session(&state, &entry).and_then(|id| state.manager.get(id)) {
        return Json(serde_json::json!({ "session": session.info(), "reused": true }))
            .into_response();
    }
    let command = match resume_command(&entry, &env) {
        Ok(command) => command,
        Err(reason) => return error(StatusCode::CONFLICT, reason),
    };
    if !entry.path.is_file() {
        return error(StatusCode::NOT_FOUND, "not-found");
    }
    let manager = state.manager.clone();
    let seed_rank = if entry.has_explicit_title {
        super::title::TitleRank::ExplicitSummary
    } else {
        super::title::TitleRank::FirstPrompt
    };
    let clean_full = super::find(&entry.agent_id)
        .and_then(|adapter| super::title::clean_title(&entry.title, seed_rank, adapter))
        .filter(|s| !s.is_empty());
    let name = clean_full
        .as_deref()
        .map(|full| super::title::truncate_session_name(full, super::title::SESSION_NAME_MAX_COLS))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| entry.agent_name.clone());
    let cwd = entry.cwd.clone();
    let result =
        tokio::task::spawn_blocking(move || manager.create(Some(name), Some(command), cwd)).await;
    match result {
        Ok(Ok(session)) => {
            session.set_launch_command(None);
            state
                .agent_sessions
                .history
                .lock()
                .unwrap()
                .launched
                .insert(
                    (entry.agent_id.clone(), entry.agent_session_id.clone()),
                    session.id,
                );
            let snapshot = state.agent_sessions.apply(
                &entry.agent_id,
                &entry.agent_session_id,
                Some(session.id),
                super::store::Update {
                    cwd: entry.cwd,
                    title: clean_full.clone(),
                    transcript: Some(entry.path.to_string_lossy().into_owned()),
                    ..Default::default()
                },
            );
            if let Some(full_title) = clean_full {
                state.agent_sessions.seed_auto_title(
                    session.id,
                    &entry.agent_id,
                    &entry.agent_session_id,
                    full_title,
                    seed_rank,
                );
            }
            state.manager.publish(snapshot.to_msg());
            super::title::ensure_osc_watcher(&state, session.id);
            if let Some(adapter) = super::find(&entry.agent_id) {
                super::process::watch_agent(&state, adapter, &snapshot, "SessionStart").await;
            }
            Json(serde_json::json!({ "session": session.info(), "reused": false })).into_response()
        }
        _ => error(StatusCode::INTERNAL_SERVER_ERROR, "spawn-failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    fn fixture(root: &Path, relative: &str, body: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    #[test]
    fn metadata_uses_human_prompts_after_large_bootstrap_and_latest_conversation_text() {
        let home = tempfile::tempdir().unwrap();
        let rows = [
            serde_json::json!({"type":"session_meta","payload":{"id":"codex-meta","cwd":"/work/one"}}),
            serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":format!("# AGENTS.md instructions\n{}", "x".repeat(40_000))}]}}),
            serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>host</environment_context>"}]}}),
            serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":"Fix session history titles"}}),
            serde_json::json!({"type":"turn_context","payload":{"model":"gpt-test"}}),
            serde_json::json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Titles now use the first human request."}]}}),
        ];
        let source = rows.iter().map(|v| format!("{v}\n")).collect::<String>();
        fixture(
            home.path(),
            ".codex/sessions/2026/10/18/rollout-meta.jsonl",
            &source,
        );
        let env = DetectEnv {
            home: home.path().into(),
            path: None,
        };
        let entry = scan(&env).entries.remove(0);
        assert_eq!(entry.title, "Fix session history titles");
        assert_eq!(entry.model.as_deref(), Some("gpt-test"));
        assert_eq!(
            entry.description.as_deref(),
            Some("Titles now use the first human request.")
        );
        fixture(
            home.path(),
            ".codex/session_index.jsonl",
            "{\"id\":\"codex-meta\",\"thread_name\":\"My custom title\"}\n",
        );
        assert_eq!(scan(&env).entries[0].title, "My custom title");
    }

    #[test]
    fn prompt_history_recovers_titles_beyond_the_sampling_budget() {
        let home = tempfile::tempdir().unwrap();
        let padding = "x".repeat(HEAD_BYTES as usize + TAIL_BYTES as usize);
        fixture(
            home.path(),
            ".codex/sessions/2026/10/18/rollout-large.jsonl",
            &format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"large\"}}}}\n{{\"type\":\"instructions\",\"text\":\"{padding}\"}}\n"
            ),
        );
        fixture(
            home.path(),
            ".codex/history.jsonl",
            "{\"session_id\":\"large\",\"text\":\"Recovered human request\"}\n",
        );
        let env = DetectEnv {
            home: home.path().into(),
            path: None,
        };
        let entry = scan(&env).entries.remove(0);
        assert_eq!(entry.title, "Recovered human request");
        assert_eq!(
            entry.description.as_deref(),
            Some("Recovered human request")
        );
    }

    #[test]
    fn claude_and_pi_keep_titles_models_and_text_separate_from_tool_output() {
        let home = tempfile::tempdir().unwrap();
        fixture(
            home.path(),
            ".claude/projects/p/claude.jsonl",
            concat!(
                "{\"sessionId\":\"claude\",\"type\":\"user\",\"message\":{\"content\":\"First Claude prompt\"}}\n",
                "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-test\",\"content\":[{\"type\":\"text\",\"text\":\"Latest Claude answer\"}]}}\n",
                "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"content\":\"Not a description\"}]}}\n"
            ),
        );
        fixture(
            home.path(),
            ".pi/agent/sessions/p/pi.jsonl",
            concat!(
                "{\"type\":\"session\",\"id\":\"pi-meta\"}\n",
                "{\"type\":\"model_change\",\"modelId\":\"pi-test\"}\n",
                "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"First Pi prompt\"}}\n"
            ),
        );
        let catalog = scan(&DetectEnv {
            home: home.path().into(),
            path: None,
        });
        let claude = catalog
            .entries
            .iter()
            .find(|e| e.agent_id == "claude-code")
            .unwrap();
        assert_eq!(claude.title, "First Claude prompt");
        assert_eq!(claude.model.as_deref(), Some("claude-test"));
        assert_eq!(claude.description.as_deref(), Some("Latest Claude answer"));
        let pi = catalog.entries.iter().find(|e| e.agent_id == "pi").unwrap();
        assert_eq!(pi.title, "First Pi prompt");
        assert_eq!(pi.model.as_deref(), Some("pi-test"));
    }

    #[tokio::test]
    async fn workspace_filter_is_exact_and_applied_before_pagination() {
        let home = tempfile::tempdir().unwrap();
        for (id, cwd) in [
            ("one", "/work/one"),
            ("two", "/work/two"),
            ("child", "/work/one/child"),
        ] {
            fixture(
                home.path(),
                &format!(".codex/sessions/2026/10/18/{id}.jsonl"),
                &format!(
                    "{}\n",
                    serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":cwd}})
                ),
            );
        }
        let state = state();
        *state.agent_sessions.history.lock().unwrap() = scan(&DetectEnv {
            home: home.path().into(),
            path: None,
        });
        let response = list(
            State(state),
            headers(),
            Query(ListQuery {
                workspace: "/work/one".into(),
                limit: Some(1),
                ..Default::default()
            }),
        )
        .await;
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 8192)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["total"], 1);
        assert_eq!(body["sessions"][0]["agent_session_id"], "one");
        assert_eq!(body["workspaces"].as_array().unwrap().len(), 3);
        assert!(body["next_offset"].is_null());
    }

    #[test]
    fn discovers_stores_deduplicates_and_skips_subagents_and_corruption() {
        let home = tempfile::tempdir().unwrap();
        fixture(
            home.path(),
            ".claude/projects/project/claude-1.jsonl",
            "{\"sessionId\":\"claude-1\",\"cwd\":\"/repo\",\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"First prompt\"}}\n{\"type\":\"custom-title\",\"customTitle\":\"Named Claude\"}\n",
        );
        fixture(
            home.path(),
            ".claude/projects/project/agent-child.jsonl",
            "{}\n",
        );
        fixture(
            home.path(),
            ".claude/projects/project/broken.jsonl",
            "broken\n",
        );
        let codex =
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"codex-1\",\"cwd\":\"/repo\"}}\n";
        fixture(
            home.path(),
            ".codex/sessions/2026/10/16/rollout-codex-1.jsonl",
            codex,
        );
        fixture(
            home.path(),
            ".codex/archived_sessions/rollout-codex-1.jsonl",
            codex,
        );
        fixture(
            home.path(),
            ".codex/session_index.jsonl",
            "{\"id\":\"codex-1\",\"thread_name\":\"Renamed Codex\"}\n",
        );
        fixture(
            home.path(),
            ".pi/agent/sessions/project/stamp_pi-1.jsonl",
            "{\"type\":\"session\",\"id\":\"pi-1\",\"cwd\":\"/repo\"}\n{\"type\":\"session_info\",\"name\":\"Named Pi\"}\n",
        );
        fixture(
            home.path(),
            ".grok/sessions/project/grok-1/updates.jsonl",
            "{\"params\":{\"sessionId\":\"grok-1\"}}\n",
        );
        fixture(
            home.path(),
            ".grok/sessions/project/grok-1/metadata.json",
            "{\"title\":\"Named Grok\",\"cwd\":\"/repo\"}",
        );
        fixture(
            home.path(),
            ".gemini/antigravity-cli/brain/agy-1/.system_generated/logs/transcript_full.jsonl",
            "{}\n",
        );
        let env = DetectEnv {
            home: home.path().into(),
            path: None,
        };
        let result = scan(&env);
        assert_eq!(result.entries.len(), 5);
        assert_eq!(result.skipped, 1);
        assert!(!result.truncated);
        let claude = result
            .entries
            .iter()
            .find(|e| e.agent_id == "claude-code")
            .unwrap();
        assert_eq!(claude.title, "Named Claude");
        assert_eq!(claude.cwd.as_deref(), Some("/repo"));
        assert_eq!(
            result
                .entries
                .iter()
                .find(|e| e.agent_id == "grok")
                .unwrap()
                .title,
            "Named Grok"
        );
        assert_eq!(
            result
                .entries
                .iter()
                .find(|e| e.agent_id == "codex")
                .unwrap()
                .title,
            "Renamed Codex"
        );
        assert_eq!(
            result
                .entries
                .iter()
                .find(|e| e.agent_id == "antigravity")
                .unwrap()
                .agent_session_id,
            "agy-1"
        );
        assert!(result.entries.iter().all(|e| !e.can_resume));
    }

    #[test]
    fn resume_requires_an_existing_cwd_and_cli_and_pi_uses_its_file() {
        let home = tempfile::tempdir().unwrap();
        fixture(
            home.path(),
            ".pi/agent/sessions/project/stamp_pi-1.jsonl",
            &format!(
                "{{\"type\":\"session\",\"id\":\"pi-1\",\"cwd\":{}}}\n",
                serde_json::to_string(&home.path()).unwrap()
            ),
        );
        let mut env = DetectEnv {
            home: home.path().into(),
            path: None,
        };
        let entry = scan(&env).entries.remove(0);
        assert_eq!(resume_command(&entry, &env), Err("missing-cli"));
        let bin = home.path().join("bin");
        fs::create_dir(&bin).unwrap();
        fs::write(
            bin.join(if cfg!(windows) { "pi.cmd" } else { "pi" }),
            "unused fixture",
        )
        .unwrap();
        env.path = Some(std::env::join_paths([bin]).unwrap());
        let command = resume_command(&entry, &env).unwrap().join(" ");
        assert!(command.contains("--session"));
        assert!(command.contains("stamp_pi-1.jsonl"));
        let mut invalid = entry.clone();
        invalid.agent_session_id = "--eval=bad".into();
        assert_eq!(resume_command(&invalid, &env), Err("not-found"));
        invalid.agent_session_id = "--help".into();
        assert_eq!(resume_command(&invalid, &env), Err("not-found"));
        invalid = entry;
        invalid.cwd = Some(home.path().join("gone").to_string_lossy().into_owned());
        assert_eq!(resume_command(&invalid, &env), Err("missing-directory"));
    }

    fn state() -> AppState {
        AppState {
            manager: crate::session::manager::SessionManager::new(1 << 20, Default::default()),
            token: "test".into(),
            launchers: Arc::new(Vec::new()),
            listen_port: 0,
            agents: Default::default(),
            agent_sessions: Arc::new(super::super::store::AgentSessionStore::new()),
            cloud: Default::default(),
            web_title: Default::default(),
            mcp: Default::default(),
            files: Default::default(),
            preview_tickets: Arc::new(crate::files::tickets::PreviewTicketStore::new()),
        }
    }

    fn headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("Authorization", "Bearer test".parse().unwrap());
        headers
    }

    #[tokio::test]
    async fn history_is_authenticated_and_obeys_transcript_gate() {
        let mut state = state();
        assert_eq!(
            list(
                State(state.clone()),
                HeaderMap::new(),
                Query(ListQuery::default())
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
        state.agents.transcript_enabled = false;
        assert_eq!(
            list(State(state.clone()), headers(), Query(ListQuery::default()))
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        assert!(
            state
                .agent_sessions
                .history
                .lock()
                .unwrap()
                .refreshed
                .is_none()
        );
        let key = Key {
            agent_id: "codex".into(),
            agent_session_id: "missing".into(),
        };
        assert_eq!(
            open(State(state), headers(), Json(key)).await.status(),
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn existing_terminal_wins_even_without_a_transcript_or_cli() {
        let state = state();
        let session = state.manager.create(None, None, None).unwrap();
        state
            .agent_sessions
            .apply("codex", "known", Some(session.id), Default::default());
        let response = open(
            State(state.clone()),
            headers(),
            Json(Key {
                agent_id: "codex".into(),
                agent_session_id: "known".into(),
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["session"]["id"], session.id);
        assert_eq!(body["reused"], true);
        assert_eq!(state.manager.list().len(), 1);
        assert!(
            state
                .agent_sessions
                .history
                .lock()
                .unwrap()
                .refreshed
                .is_none()
        );
        state.manager.kill(session.id);
    }

    #[tokio::test]
    async fn concurrent_resume_creates_one_real_pty_with_literal_arguments() {
        let home = tempfile::Builder::new()
            .prefix("history space's ")
            .tempdir()
            .unwrap();
        let bin = home.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let record = home.path().join("arguments.txt");
        #[cfg(windows)]
        fixture(
            &bin,
            "claude.cmd",
            &format!(
                "@echo off\r\necho %~1 %~2 > \"{0}\"\r\ncd >> \"{0}\"\r\nset /p waiting=\r\n",
                record.display()
            ),
        );
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            fixture(
                &bin,
                "claude",
                &format!(
                    "#!/bin/sh\nprintf '%s %s\\n' \"$1\" \"$2\" > '{0}'\npwd >> '{0}'\nread waiting\n",
                    record.to_string_lossy().replace('\'', "'\\''")
                ),
            );
            fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
        }
        fixture(
            home.path(),
            ".claude/projects/project/session-1.jsonl",
            &format!(
                "{{\"sessionId\":\"session-1\",\"cwd\":{},\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"Resume test\"}}}}\n",
                serde_json::to_string(home.path()).unwrap()
            ),
        );
        let env = || DetectEnv {
            home: home.path().into(),
            path: Some(std::env::join_paths([&bin]).unwrap()),
        };
        let state = state();
        *state.agent_sessions.history.lock().unwrap() = scan(&env());
        let key = Key {
            agent_id: "claude-code".into(),
            agent_session_id: "session-1".into(),
        };
        let (a, b) = tokio::join!(
            open_with_env(state.clone(), headers(), key.clone(), env()),
            open_with_env(state.clone(), headers(), key, env()),
        );
        let codes = (a.status(), b.status());
        let a: Value =
            serde_json::from_slice(&axum::body::to_bytes(a.into_body(), 4096).await.unwrap())
                .unwrap();
        let b: Value =
            serde_json::from_slice(&axum::body::to_bytes(b.into_body(), 4096).await.unwrap())
                .unwrap();
        let mut arguments = String::new();
        for _ in 0..200 {
            if let Ok(content) = fs::read_to_string(&record)
                && content.lines().nth(1).is_some_and(|line| !line.trim().is_empty())
            {
                arguments = content;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if arguments.is_empty() {
            arguments = fs::read_to_string(&record).unwrap_or_default();
        }
        let sessions = state.manager.list();
        for session in &sessions {
            state.manager.kill(session.id);
        }
        assert_eq!(codes, (StatusCode::OK, StatusCode::OK), "{a} / {b}");
        assert_eq!(sessions.len(), 1);
        assert_eq!(a["session"]["id"], b["session"]["id"]);
        assert_eq!(a["reused"], false);
        assert_eq!(b["reused"], true);
        assert!(arguments.contains("--resume"), "{arguments:?}");
        assert!(arguments.contains("session-1"), "{arguments:?}");
        let actual_cwd = arguments.lines().nth(1).unwrap_or_default().trim();
        assert_eq!(
            fs::canonicalize(actual_cwd).unwrap(),
            fs::canonicalize(home.path()).unwrap()
        );
    }

    #[tokio::test]
    async fn search_pagination_and_live_links_are_resolved_on_the_server() {
        let home = tempfile::tempdir().unwrap();
        for index in 0..3 {
            fixture(
                home.path(),
                &format!(".codex/sessions/2026/10/16/rollout-{index}.jsonl"),
                &format!(
                    "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"codex-{index}\",\"cwd\":\"/repo\"}}}}\n"
                ),
            );
        }
        let state = state();
        *state.agent_sessions.history.lock().unwrap() = scan(&DetectEnv {
            home: home.path().into(),
            path: None,
        });
        let response = list(
            State(state),
            headers(),
            Query(ListQuery {
                q: "REPO".into(),
                agent_id: "codex".into(),
                limit: Some(1),
                offset: 1,
                ..Default::default()
            }),
        )
        .await;
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 8192)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["total"], 3);
        assert_eq!(body["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(body["next_offset"], 2);
        assert!(body["sessions"][0].get("path").is_none());
    }

    #[tokio::test]
    async fn switching_agent_sessions_does_not_reuse_a_stale_terminal_link() {
        let state = state();
        let session = state.manager.create(None, None, None).unwrap();
        let entry = Entry {
            agent_id: "codex".into(),
            agent_name: "Codex".into(),
            agent_session_id: "old".into(),
            title: "Old conversation".into(),
            description: None,
            model: None,
            cwd: None,
            updated_at: 0,
            terminal_session: None,
            can_resume: false,
            unavailable_reason: None,
            has_explicit_title: false,
            path: PathBuf::new(),
        };
        state
            .agent_sessions
            .history
            .lock()
            .unwrap()
            .launched
            .insert(("codex".into(), "old".into()), session.id);
        state
            .agent_sessions
            .apply("codex", "old", Some(session.id), Default::default());
        let before = live_session(&state, &entry);
        state.agent_sessions.apply_superseding(
            "codex",
            "new",
            Some(session.id),
            Default::default(),
        );
        let after = live_session(&state, &entry);
        state.manager.kill(session.id);
        assert_eq!(before, Some(session.id));
        assert_eq!(after, None);
    }

    #[test]
    fn index_limit_counts_distinct_sessions_instead_of_candidate_files() {
        let home = tempfile::tempdir().unwrap();
        for index in 0..1002 {
            let body = format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"codex-{index}\",\"cwd\":\"/repo\"}}}}\n"
            );
            fixture(
                home.path(),
                &format!(".codex/sessions/2026/10/16/rollout-{index}.jsonl"),
                &body,
            );
            fixture(
                home.path(),
                &format!(".codex/archived_sessions/rollout-{index}.jsonl"),
                &body,
            );
        }
        let catalog = scan(&DetectEnv {
            home: home.path().into(),
            path: None,
        });
        assert_eq!(catalog.entries.len(), MAX_SESSIONS);
        assert_eq!(
            catalog
                .entries
                .iter()
                .map(|e| &e.agent_session_id)
                .collect::<HashSet<_>>()
                .len(),
            MAX_SESSIONS
        );
        assert!(catalog.truncated);
    }

    #[tokio::test]
    async fn background_indexing_does_not_wait_for_a_client_or_rescan_each_page() {
        let home = tempfile::tempdir().unwrap();
        fixture(
            home.path(),
            ".codex/sessions/2026/10/16/rollout-one.jsonl",
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"one\",\"cwd\":\"/repo\"}}\n",
        );
        let state = state();
        start_index_with_env(
            &state,
            false,
            DetectEnv {
                home: home.path().into(),
                path: None,
            },
        );
        assert!(state.agent_sessions.history.lock().unwrap().indexing);
        let response = list(State(state.clone()), headers(), Query(ListQuery::default())).await;
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 8192)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["indexing"], true);
        for _ in 0..200 {
            if !state.agent_sessions.history.lock().unwrap().indexing {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let indexed_at = state.agent_sessions.history.lock().unwrap().refreshed;
        assert!(indexed_at.is_some());
        // Reading pages uses this completed snapshot even if files have changed on disk.
        fixture(
            home.path(),
            ".codex/sessions/2026/10/16/rollout-two.jsonl",
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"two\",\"cwd\":\"/repo\"}}\n",
        );
        let response = list(State(state.clone()), headers(), Query(ListQuery::default())).await;
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 8192)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["total"], 1);
        assert_eq!(body["max_sessions"], 1000);
        assert_eq!(body["indexing"], false);
        assert_eq!(
            state.agent_sessions.history.lock().unwrap().refreshed,
            indexed_at
        );
        // Explicit refresh runs asynchronously too, and swaps the completed index atomically.
        start_index_with_env(
            &state,
            true,
            DetectEnv {
                home: home.path().into(),
                path: None,
            },
        );
        assert_eq!(
            state.agent_sessions.history.lock().unwrap().entries.len(),
            1
        );
        for _ in 0..200 {
            if !state.agent_sessions.history.lock().unwrap().indexing {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            state.agent_sessions.history.lock().unwrap().entries.len(),
            2
        );
    }

    #[test]
    fn scans_opencode_and_copilot_history_sessions() {
        let home = tempfile::tempdir().unwrap();
        let ws = home.path().join("project");
        fs::create_dir_all(&ws).unwrap();
        let ws_str = ws.to_string_lossy().replace('\\', "\\\\");

        fixture(
            home.path(),
            ".local/share/opencode/gateterm-sessions/ses_open1.jsonl",
            &format!(
                "{{\"type\":\"session\",\"id\":\"ses_open1\",\"cwd\":\"{ws_str}\",\"title\":\"OpenCode Title\",\"model\":\"claude-sonnet-4\"}}\n\
                 {{\"id\":\"m1\",\"type\":\"message\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"hello opencode\"}}]}}}}\n"
            ),
        );
        fixture(
            home.path(),
            ".copilot/session-state/0bd6225d-12e2-4e6d-aef7-c11dd0753a2e/workspace.yaml",
            &format!("id: 0bd6225d-12e2-4e6d-aef7-c11dd0753a2e\ncwd: {ws}\nname: \"Copilot Title\"\nuser_named: true\n", ws = ws.display()),
        );
        fixture(
            home.path(),
            ".copilot/session-state/0bd6225d-12e2-4e6d-aef7-c11dd0753a2e/events.jsonl",
            &format!(
                "{{\"type\":\"session.start\",\"data\":{{\"sessionId\":\"0bd6225d-12e2-4e6d-aef7-c11dd0753a2e\",\"selectedModel\":\"gpt-5\",\"context\":{{\"cwd\":\"{ws_str}\"}}}},\"id\":\"e0\",\"timestamp\":\"2026-07-31T08:13:02.078Z\"}}\n\
                 {{\"type\":\"user.message\",\"data\":{{\"content\":\"hello copilot\"}},\"id\":\"e1\",\"timestamp\":\"2026-07-31T08:13:18.610Z\"}}\n"
            ),
        );

        let catalog = scan(&DetectEnv {
            home: home.path().to_path_buf(),
            path: None,
        });
        let oc = catalog
            .entries
            .iter()
            .find(|e| e.agent_id == "opencode")
            .expect("should find opencode history entry");
        assert_eq!(oc.agent_session_id, "ses_open1");
        assert_eq!(oc.title, "OpenCode Title");
        assert_eq!(oc.model.as_deref(), Some("claude-sonnet-4"));

        let cop = catalog
            .entries
            .iter()
            .find(|e| e.agent_id == "copilot")
            .expect("should find copilot history entry");
        assert_eq!(cop.agent_session_id, "0bd6225d-12e2-4e6d-aef7-c11dd0753a2e");
        assert_eq!(cop.title, "Copilot Title");
        assert_eq!(cop.model.as_deref(), Some("gpt-5"));
    }

    #[test]
    fn every_registered_adapter_declares_history_roots_and_resume_spec() {
        let home = Path::new("/tmp/home");
        for adapter in super::super::registry() {
            assert!(
                !adapter.history_roots(home).is_empty(),
                "{} missing history_roots",
                adapter.id()
            );
            assert!(
                adapter.resume_spec().is_some(),
                "{} missing resume_spec",
                adapter.id()
            );
        }
    }

    #[tokio::test]
    async fn start_index_defers_env_resolution_to_background_and_skips_when_already_indexed() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let home = tempfile::tempdir().unwrap();
        let home_path = home.path().to_path_buf();
        let state = state();
        let caller_thread = std::thread::current().id();
        let resolved_on_caller = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));

        let resolved_on_caller_clone = Arc::clone(&resolved_on_caller);
        let calls_clone = Arc::clone(&calls);
        let home_clone = home_path.clone();
        start_index_with(&state, false, move || {
            calls_clone.fetch_add(1, Ordering::SeqCst);
            if std::thread::current().id() == caller_thread {
                resolved_on_caller_clone.store(true, Ordering::SeqCst);
            }
            DetectEnv {
                home: home_clone,
                path: None,
            }
        });
        assert!(
            !resolved_on_caller.load(Ordering::SeqCst),
            "env resolution must run on the background blocking pool, not synchronously on the caller thread"
        );
        for _ in 0..200 {
            if !state.agent_sessions.history.lock().unwrap().indexing {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Already indexed and refresh=false: resolver must not be invoked at all.
        let skipped_calls = Arc::new(AtomicUsize::new(0));
        let skipped_calls_clone = Arc::clone(&skipped_calls);
        start_index_with(&state, false, move || {
            skipped_calls_clone.fetch_add(1, Ordering::SeqCst);
            DetectEnv {
                home: home_path,
                path: None,
            }
        });
        assert_eq!(skipped_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn has_explicit_title_tracks_explicit_sources_and_is_skipped_in_json() {
        let home = tempfile::tempdir().unwrap();
        fixture(
            home.path(),
            ".claude/projects/p/prompt.jsonl",
            "{\"sessionId\":\"c-prompt\",\"type\":\"user\",\"message\":{\"content\":\"First prompt\"}}\n",
        );
        fixture(
            home.path(),
            ".claude/projects/p/named.jsonl",
            "{\"sessionId\":\"c-named\",\"type\":\"user\",\"message\":{\"content\":\"First prompt\"}}\n{\"type\":\"custom-title\",\"customTitle\":\"Explicit Claude\"}\n",
        );
        fixture(
            home.path(),
            ".codex/sessions/2026/11/23/rollout-codex.jsonl",
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"codex-idx\",\"cwd\":\"/repo\"}}\n{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"Fallback prompt\"}}\n",
        );
        fixture(
            home.path(),
            ".codex/session_index.jsonl",
            "{\"id\":\"codex-idx\",\"thread_name\":\"Codex Index Title\"}\n",
        );

        let catalog = scan(&DetectEnv {
            home: home.path().into(),
            path: None,
        });
        let c_prompt = catalog
            .entries
            .iter()
            .find(|e| e.agent_session_id == "c-prompt")
            .unwrap();
        assert!(!c_prompt.has_explicit_title);
        let serialized = serde_json::to_value(c_prompt).unwrap();
        assert!(serialized.get("has_explicit_title").is_none());

        let c_named = catalog
            .entries
            .iter()
            .find(|e| e.agent_session_id == "c-named")
            .unwrap();
        assert!(c_named.has_explicit_title);

        let codex_idx = catalog
            .entries
            .iter()
            .find(|e| e.agent_session_id == "codex-idx")
            .unwrap();
        assert!(codex_idx.has_explicit_title);
    }

    #[tokio::test]
    async fn open_uses_concise_title_without_brand_prefix_and_respects_title_rank() {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join("bin");
        fs::create_dir(&bin).unwrap();
        #[cfg(windows)]
        fixture(
            &bin,
            "claude.cmd",
            "@echo off\r\nset /p waiting=\r\n",
        );
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            fixture(&bin, "claude", "#!/bin/sh\nread waiting\n");
            fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
        }

        let ws = serde_json::to_string(home.path()).unwrap();
        let long_prompt = "Implement remote clipboard synchronization across multiple browsers";
        fixture(
            home.path(),
            ".claude/projects/p/s-prompt.jsonl",
            &format!(
                "{{\"sessionId\":\"s-prompt\",\"cwd\":{ws},\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":{}}}}}\n",
                serde_json::to_string(&format!("## {long_prompt}")).unwrap()
            ),
        );
        fixture(
            home.path(),
            ".claude/projects/p/s-explicit.jsonl",
            &format!(
                "{{\"sessionId\":\"s-explicit\",\"cwd\":{ws},\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"Ignore fallback\"}}}}\n\
                 {{\"type\":\"custom-title\",\"customTitle\":\"Claude Code: Explicit Summary\"}}\n"
            ),
        );
        fixture(
            home.path(),
            ".claude/projects/p/s-empty.jsonl",
            &format!(
                "{{\"sessionId\":\"s-empty\",\"cwd\":{ws},\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"<system-reminder>ignore</system-reminder>\"}}}}\n"
            ),
        );

        let env = || DetectEnv {
            home: home.path().into(),
            path: Some(std::env::join_paths([&bin]).unwrap()),
        };
        let state = state();
        *state.agent_sessions.history.lock().unwrap() = scan(&env());

        // 1. Prompt-seeded session: concise title without "{agent_name} · " prefix, and OscTitle can upgrade it.
        let r_prompt = open_with_env(
            state.clone(),
            headers(),
            Key {
                agent_id: "claude-code".into(),
                agent_session_id: "s-prompt".into(),
            },
            env(),
        )
        .await;
        assert_eq!(r_prompt.status(), StatusCode::OK);
        let body_prompt: Value = serde_json::from_slice(
            &axum::body::to_bytes(r_prompt.into_body(), 4096).await.unwrap(),
        )
        .unwrap();
        let sid_prompt = body_prompt["session"]["id"].as_u64().unwrap();
        let name_prompt = body_prompt["session"]["name"].as_str().unwrap();
        assert!(!name_prompt.contains("Claude Code · "), "{name_prompt:?}");
        assert!(
            super::super::title::display_width(name_prompt)
                <= super::super::title::SESSION_NAME_MAX_COLS,
            "{name_prompt:?}"
        );
        assert_eq!(
            state
                .agent_sessions
                .snapshot("claude-code", "s-prompt")
                .and_then(|s| s.title),
            Some(long_prompt.to_string())
        );
        assert!(
            !state.agent_sessions.claim_title_watcher(sid_prompt),
            "open_with_env must start the OSC watcher"
        );
        assert!(state.agent_sessions.apply_auto_title(
            &state.manager,
            sid_prompt,
            "claude-code",
            "s-prompt",
            "✳ Claude Code: Upgraded Live OSC",
            super::super::title::TitleRank::OscTitle,
        ));
        assert_eq!(
            state.manager.get(sid_prompt).unwrap().info().name,
            "Upgraded Live OSC"
        );
        state.manager.kill(sid_prompt);

        // 2. Explicitly titled session: brand prefix cleaned, and OscTitle must NOT downgrade it.
        let r_explicit = open_with_env(
            state.clone(),
            headers(),
            Key {
                agent_id: "claude-code".into(),
                agent_session_id: "s-explicit".into(),
            },
            env(),
        )
        .await;
        assert_eq!(r_explicit.status(), StatusCode::OK);
        let body_explicit: Value = serde_json::from_slice(
            &axum::body::to_bytes(r_explicit.into_body(), 4096).await.unwrap(),
        )
        .unwrap();
        let sid_explicit = body_explicit["session"]["id"].as_u64().unwrap();
        assert_eq!(body_explicit["session"]["name"], "Explicit Summary");
        assert!(!state.agent_sessions.apply_auto_title(
            &state.manager,
            sid_explicit,
            "claude-code",
            "s-explicit",
            "Lower Osc Title",
            super::super::title::TitleRank::OscTitle,
        ));
        assert_eq!(
            state.manager.get(sid_explicit).unwrap().info().name,
            "Explicit Summary"
        );
        state.manager.kill(sid_explicit);

        // 3. Empty title: falls back to entry.agent_name ONLY when cleaned title is empty.
        let r_empty = open_with_env(
            state.clone(),
            headers(),
            Key {
                agent_id: "claude-code".into(),
                agent_session_id: "s-empty".into(),
            },
            env(),
        )
        .await;
        assert_eq!(r_empty.status(), StatusCode::OK);
        let body_empty: Value = serde_json::from_slice(
            &axum::body::to_bytes(r_empty.into_body(), 4096).await.unwrap(),
        )
        .unwrap();
        let sid_empty = body_empty["session"]["id"].as_u64().unwrap();
        assert_eq!(body_empty["session"]["name"], "Claude Code");
        assert_eq!(
            state
                .agent_sessions
                .snapshot("claude-code", "s-empty")
                .and_then(|s| s.title),
            None
        );
        state.manager.kill(sid_empty);
    }

    #[tokio::test]
    async fn messages_endpoint_supports_backward_pagination_and_resets_invalid_cursors() {
        let home = tempfile::tempdir().unwrap();
        let line = |id: usize, text: &str| -> String {
            format!(
                "{}\n",
                serde_json::json!({
                    "sessionId": "claude-paginated",
                    "type": "user",
                    "uuid": format!("m{id}"),
                    "message": { "role": "user", "content": text }
                })
            )
        };
        fixture(
            home.path(),
            ".claude/projects/p/claude-paginated.jsonl",
            &(0..450).map(|i| line(i, "hello")).collect::<String>(),
        );

        let metadata = format!(
            "{}\n",
            serde_json::json!({"type": "metadata", "padding": "x".repeat(100_000)})
        );
        let meta_body = format!(
            "{}\n{}",
            serde_json::json!({
                "sessionId": "claude-meta-tail",
                "type": "user",
                "uuid": "early-prompt",
                "message": { "role": "user", "content": "Earlier user prompt" }
            }),
            metadata.repeat(50)
        );
        fixture(
            home.path(),
            ".claude/projects/p/claude-meta-tail.jsonl",
            &meta_body,
        );

        let state = state();
        *state.agent_sessions.history.lock().unwrap() = scan(&DetectEnv {
            home: home.path().into(),
            path: None,
        });

        let fetch = |agent_session_id: &str, before: Option<String>, hdrs: HeaderMap| {
            let state = state.clone();
            let agent_session_id = agent_session_id.to_string();
            async move {
                messages(
                    State(state),
                    hdrs,
                    Query(HistoryMessagesQuery {
                        agent_id: "claude-code".into(),
                        agent_session_id,
                        before,
                    }),
                )
                .await
            }
        };

        let parse_body = |resp: Response| async move {
            let status = resp.status();
            let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            (status, body)
        };

        // 1. Initial call (before: None) returns tail with older_cursor and reset == true.
        let (status, first) = parse_body(fetch("claude-paginated", None, headers()).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(first["source"], "transcript");
        assert_eq!(first["reset"], true);
        assert!(first["older_cursor"].as_str().is_some());

        let msg_ids = |v: &Value| -> Vec<String> {
            v["messages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["id"].as_str().unwrap().to_string())
                .collect()
        };

        let tail_ids = msg_ids(&first);
        let mut all_ids = tail_ids.clone();
        let mut cursor = first["older_cursor"].as_str().map(str::to_string);
        let mut visited = HashSet::new();

        // 2. Looping with before until older_cursor is None yields !reset pages and all 450 IDs.
        while let Some(before) = cursor {
            assert!(visited.insert(before.clone()), "backward cursor stalled");
            let (st, page) =
                parse_body(fetch("claude-paginated", Some(before), headers()).await).await;
            assert_eq!(st, StatusCode::OK);
            assert_eq!(page["source"], "transcript");
            assert_eq!(page["reset"], false);
            let mut earlier = msg_ids(&page);
            earlier.extend(all_ids);
            all_ids = earlier;
            cursor = page["older_cursor"].as_str().map(str::to_string);
        }
        assert_eq!(
            all_ids,
            (0..450).map(|i| format!("m{i}")).collect::<Vec<_>>()
        );

        // 3. Empty before behaves identically to before: None.
        let (st_empty, empty_before) =
            parse_body(fetch("claude-paginated", Some(String::new()), headers()).await).await;
        assert_eq!(st_empty, StatusCode::OK);
        assert_eq!(empty_before["reset"], true);
        assert_eq!(msg_ids(&empty_before), tail_ids);

        // 4. Malformed before returns reset == true with a valid fresh tail window.
        let (st_bad, malformed) =
            parse_body(fetch("claude-paginated", Some("garbage".into()), headers()).await).await;
        assert_eq!(st_bad, StatusCode::OK);
        assert_eq!(malformed["reset"], true);
        assert_eq!(msg_ids(&malformed), tail_ids);

        // 5. Trailing >4 MiB metadata-only returns empty messages with older_cursor, and paging recovers prompt.
        let (st_meta, mut meta_page) =
            parse_body(fetch("claude-meta-tail", None, headers()).await).await;
        assert_eq!(st_meta, StatusCode::OK);
        assert_eq!(meta_page["reset"], true);
        assert!(meta_page["messages"].as_array().unwrap().is_empty());
        assert!(meta_page["older_cursor"].as_str().is_some());

        let mut recovered = Vec::new();
        let mut meta_visited = HashSet::new();
        while let Some(before) = meta_page["older_cursor"].as_str().map(str::to_string) {
            assert!(meta_visited.insert(before.clone()));
            let (st, page) =
                parse_body(fetch("claude-meta-tail", Some(before), headers()).await).await;
            assert_eq!(st, StatusCode::OK);
            assert_eq!(page["reset"], false);
            let mut earlier = msg_ids(&page);
            earlier.extend(recovered);
            recovered = earlier;
            meta_page = page;
        }
        assert_eq!(recovered, vec!["early-prompt"]);

        // 6. Unauthenticated returns 401 and unknown session returns 404 even with before.
        let unauth = fetch("claude-paginated", Some("cursor".into()), HeaderMap::new()).await;
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
        let missing = fetch("does-not-exist", Some("cursor".into()), headers()).await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }
}
