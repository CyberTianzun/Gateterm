use std::time::Duration;

use anyhow::{Context, Result, bail};
use gateterm_protocol::{AgentState, SessionInfo};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::client::mcp::{McpServerIdentity, McpServerStatus};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherItem {
    pub id: String,
    pub provider: String,
    pub name: String,
    pub detail: String,
    pub command: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct LaunchersEnvelope {
    pub launchers: Vec<LauncherItem>,
}

fn deserialize_lenient_bool<'de, D>(deserializer: D) -> std::result::Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    Ok(matches!(val, Some(Value::Bool(true))))
}

fn deserialize_lenient_progress<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<u8>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    let Some(Value::Number(num)) = val else {
        return Ok(None);
    };
    if let Some(u) = num.as_u64() {
        return Ok((u <= 100).then_some(u as u8));
    }
    if let Some(i) = num.as_i64() {
        return Ok((0..=100).contains(&i).then_some(i as u8));
    }
    if let Some(f) = num.as_f64() {
        if f.is_finite() && (0.0..=100.0).contains(&f) {
            let rounded = f.round();
            if (0.0..=100.0).contains(&rounded) {
                return Ok(Some(rounded as u8));
            }
        }
    }
    Ok(None)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSessionInfo {
    pub agent_id: String,
    pub agent_session_id: String,
    #[serde(default)]
    pub session: Option<u64>,
    pub state: AgentState,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub pending: Option<String>,
    #[serde(default)]
    pub supports_transcript: bool,
    #[serde(default, deserialize_with = "deserialize_lenient_bool")]
    pub unread_done: bool,
    #[serde(default, deserialize_with = "deserialize_lenient_progress")]
    pub progress: Option<u8>,
}

impl AgentSessionInfo {
    pub fn key(&self) -> String {
        format!("{} {}", self.agent_id, self.agent_session_id)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AgentSessionsResponse {
    #[serde(default)]
    pub sessions: Vec<AgentSessionInfo>,
    #[serde(default)]
    pub transcript_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingRequestInfo {
    pub id: String,
    pub agent_id: String,
    pub agent_session_id: String,
    #[serde(default)]
    pub session: Option<u64>,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub tool_input: Value,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub expires_at: u64,
}

impl PendingRequestInfo {
    pub fn summary(&self) -> String {
        let tool = self.tool_name.as_deref().unwrap_or("Tool");
        if let Some(cmd) = self.tool_input.get("command").and_then(|v| v.as_str()) {
            return format!("{tool}: {cmd}");
        }
        if let Some(path) = self.tool_input.get("file_path").and_then(|v| v.as_str()) {
            return format!("{tool}: {path}");
        }
        if let Some(path) = self.tool_input.get("path").and_then(|v| v.as_str()) {
            return format!("{tool}: {path}");
        }
        if self.tool_input.is_null() {
            tool.to_string()
        } else {
            let raw = self.tool_input.to_string();
            let short: String = raw.chars().take(120).collect();
            format!("{tool}: {short}")
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
struct PendingEnvelope {
    #[serde(default)]
    pub pending: Vec<PendingRequestInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChatRole {
    User,
    Assistant,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ChatBlock {
    Text { text: String },
    Thinking { text: String },
    ToolUse { name: String, input: String },
    ToolResult { ok: bool, text: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: String,
    pub role: ChatRole,
    #[serde(default)]
    pub ts: Option<u64>,
    #[serde(default)]
    pub blocks: Vec<ChatBlock>,
}

fn deserialize_present_opt<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(
        Option::<String>::deserialize(deserializer)?.filter(|s| !s.is_empty()),
    ))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "kebab-case")]
pub enum ChatWindow {
    Transcript {
        #[serde(default)]
        messages: Vec<ChatMessage>,
        #[serde(default)]
        cursor: String,
        #[serde(default)]
        reset: bool,
        #[serde(default)]
        more: bool,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "deserialize_present_opt"
        )]
        older_cursor: Option<Option<String>>,
    },
    Terminal {
        #[serde(default)]
        reason: String,
    },
}

impl ChatWindow {
    pub fn older_cursor(&self) -> Option<&str> {
        match self {
            Self::Transcript { older_cursor, .. } => older_cursor
                .as_ref()
                .and_then(|o| o.as_deref())
                .filter(|s| !s.is_empty()),
            Self::Terminal { .. } => None,
        }
    }

    pub fn history_supported(&self) -> bool {
        match self {
            Self::Transcript { older_cursor, .. } => older_cursor.is_some(),
            Self::Terminal { .. } => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub agent_id: String,
    pub agent_name: String,
    pub agent_session_id: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub terminal_session: Option<u64>,
    #[serde(default)]
    pub can_resume: bool,
    #[serde(default)]
    pub unavailable_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryAgentFilter {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub installed: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HistoryPage {
    #[serde(default)]
    pub sessions: Vec<HistoryEntry>,
    #[serde(default)]
    pub agents: Vec<HistoryAgentFilter>,
    #[serde(default)]
    pub total: usize,
    #[serde(default)]
    pub next_offset: Option<usize>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub skipped: usize,
    #[serde(default)]
    pub indexing: bool,
    #[serde(default)]
    pub workspaces: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HistoryOpenResponse {
    pub session: SessionInfo,
    #[serde(default)]
    pub reused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentIntegrationStatus {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub installed: bool,
    #[serde(default)]
    pub integration: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct AgentsStatusEnvelope {
    #[serde(default)]
    pub agents: Vec<AgentIntegrationStatus>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CloudStatus {
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub email: Option<String>,
}

fn deserialize_optional_server_identity<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<McpServerIdentity>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<Value>::deserialize(deserializer)?;
    let Some(Value::Object(map)) = raw else {
        return Ok(None);
    };
    let str_field = |key: &str| map.get(key).and_then(Value::as_str).map(ToOwned::to_owned);
    let port = map
        .get("port")
        .and_then(Value::as_u64)
        .and_then(|n| u16::try_from(n).ok());
    Ok(Some(McpServerIdentity {
        instance_id: str_field("instance_id"),
        name: str_field("name"),
        hostname: str_field("hostname"),
        os: str_field("os"),
        arch: str_field("arch"),
        port,
        description: str_field("description"),
    }))
}

#[derive(Debug, Deserialize)]
struct McpStatusBody {
    enabled: bool,
    #[serde(default)]
    protocol_versions: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_optional_server_identity")]
    server: Option<McpServerIdentity>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileKind {
    Image,
    Markdown,
    Html,
    Text,
    Binary,
}

impl FileKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Markdown => "markdown",
            Self::Html => "html",
            Self::Text => "text",
            Self::Binary => "binary",
        }
    }

    pub fn from_header_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "image" => Some(Self::Image),
            "markdown" => Some(Self::Markdown),
            "html" => Some(Self::Html),
            "text" => Some(Self::Text),
            "binary" => Some(Self::Binary),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMetaResponse {
    pub path: String,
    pub name: String,
    pub kind: FileKind,
    pub mime: String,
    pub size: u64,
    #[serde(default)]
    pub modified_at: Option<u64>,
    #[serde(default)]
    pub previewable: bool,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileContentResponse {
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub canonical_path: Option<String>,
    pub kind: Option<FileKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePreviewResponse {
    pub ticket: String,
    pub entry_url: String,
    pub path: String,
    pub name: String,
    pub kind: FileKind,
    #[serde(default)]
    pub expires_in_secs: u64,
}

#[derive(Debug, Deserialize)]
struct FileErrorEnvelope {
    error: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    limit: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FileApiError {
    #[error("remote file viewer is not supported by this server version")]
    UnsupportedServer,
    #[error("file not found: {message}")]
    NotFound { message: String },
    #[error("remote file viewing is disabled: {message}")]
    Disabled { message: String },
    #[error("path is outside allowed roots: {message}")]
    OutsideAllowedRoots { message: String },
    #[error("permission denied: {message}")]
    PermissionDenied { message: String },
    #[error("file is too large: {message}")]
    TooLarge { limit: Option<u64>, message: String },
    #[error("binary file cannot be previewed: {message}")]
    Binary { message: String },
    #[error("path is a directory: {message}")]
    IsDirectory { message: String },
    #[error("path is not a regular file: {message}")]
    NotAFile { message: String },
    #[error("remote file host rejected: {message}")]
    RemoteHostRejected { message: String },
    #[error("missing base directory for relative path: {message}")]
    MissingBaseDir { message: String },
    #[error("invalid path: {message}")]
    InvalidPath { message: String },
    #[error("unauthorized: {message}")]
    Unauthorized { message: String },
    #[error("HTTP {status}: {message}")]
    Http { status: u16, message: String },
    #[error("{0}")]
    Network(String),
}

fn is_json_content_type(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type else {
        return false;
    };
    let mime = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    mime == "application/json" || mime.ends_with("+json")
}

fn is_html_content_type(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type else {
        return false;
    };
    let mime = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    mime == "text/html" || mime == "application/xhtml+xml"
}

fn percent_decode_header_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
                && let Ok(val) = u8::from_str_radix(hex, 16)
            {
                out.push(val);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl FileApiError {
    /// Classifies an HTTP status + content-type + response body from `/api/files/*`.
    ///
    /// Distinguishes non-JSON 404 / HTML SPA fallback responses returned by older
    /// servers (`UnsupportedServer`) from structured JSON error envelopes emitted
    /// by servers supporting `/api/files/*`.
    pub fn classify_http(status: u16, content_type: Option<&str>, body: &str) -> Self {
        if is_json_content_type(content_type)
            && let Ok(env) = serde_json::from_str::<FileErrorEnvelope>(body)
        {
            let msg = if env.message.trim().is_empty() {
                env.error.clone()
            } else {
                env.message
            };
            return match env.error.as_str() {
                "not_found" => Self::NotFound { message: msg },
                "disabled" => Self::Disabled { message: msg },
                "outside_allowed_roots" => Self::OutsideAllowedRoots { message: msg },
                "permission_denied" => Self::PermissionDenied { message: msg },
                "too_large" => Self::TooLarge {
                    limit: env.limit,
                    message: msg,
                },
                "binary" => Self::Binary { message: msg },
                "is_directory" => Self::IsDirectory { message: msg },
                "not_a_file" => Self::NotAFile { message: msg },
                "remote_host_rejected" => Self::RemoteHostRejected { message: msg },
                "missing_base_dir" => Self::MissingBaseDir { message: msg },
                "invalid_path" | "invalid_request" => Self::InvalidPath { message: msg },
                "unauthorized" => Self::Unauthorized { message: msg },
                _ => Self::Http {
                    status,
                    message: msg,
                },
            };
        }

        if status == 404 || status == 405 || (status == 200 && is_html_content_type(content_type)) {
            return Self::UnsupportedServer;
        }

        let trimmed = body.trim();
        let fallback_msg = if trimmed.is_empty() {
            format!("HTTP {status}")
        } else {
            trimmed.chars().take(240).collect()
        };
        match status {
            401 => Self::Unauthorized {
                message: fallback_msg,
            },
            403 => Self::PermissionDenied {
                message: fallback_msg,
            },
            413 => Self::TooLarge {
                limit: None,
                message: fallback_msg,
            },
            415 => Self::Binary {
                message: fallback_msg,
            },
            400 => Self::InvalidPath {
                message: fallback_msg,
            },
            _ => Self::Http {
                status,
                message: fallback_msg,
            },
        }
    }

    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Network(_) | Self::Http { status: 500..=599, .. })
    }
}

#[derive(Clone)]
pub struct GateHttpClient {
    http: Client,
    base_url: String,
    token: String,
}

impl GateHttpClient {
    pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            token: token.into(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub async fn fetch_file_meta(
        &self,
        path: &str,
        cwd: Option<&str>,
        base_file: Option<&str>,
    ) -> std::result::Result<FileMetaResponse, FileApiError> {
        let mut req = self
            .http
            .get(self.url("/api/files/meta"))
            .bearer_auth(&self.token)
            .query(&[("path", path)]);
        if let Some(c) = cwd.filter(|s| !s.is_empty()) {
            req = req.query(&[("cwd", c)]);
        }
        if let Some(b) = base_file.filter(|s| !s.is_empty()) {
            req = req.query(&[("base_file", b)]);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| FileApiError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp
            .text()
            .await
            .map_err(|e| FileApiError::Network(e.to_string()))?;
        if status != 200 || !is_json_content_type(content_type.as_deref()) {
            return Err(FileApiError::classify_http(
                status,
                content_type.as_deref(),
                &body,
            ));
        }
        serde_json::from_str::<FileMetaResponse>(&body)
            .map_err(|e| FileApiError::Network(format!("invalid file metadata JSON: {e}")))
    }

    pub async fn fetch_file_content(
        &self,
        path: &str,
        cwd: Option<&str>,
        base_file: Option<&str>,
    ) -> std::result::Result<FileContentResponse, FileApiError> {
        let mut req = self
            .http
            .get(self.url("/api/files/content"))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(30))
            .query(&[("path", path)]);
        if let Some(c) = cwd.filter(|s| !s.is_empty()) {
            req = req.query(&[("cwd", c)]);
        }
        if let Some(b) = base_file.filter(|s| !s.is_empty()) {
            req = req.query(&[("base_file", b)]);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| FileApiError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        let canonical_path = resp
            .headers()
            .get("x-gateterm-file-path")
            .and_then(|v| v.to_str().ok())
            .map(percent_decode_header_path);
        let kind = resp
            .headers()
            .get("x-gateterm-file-kind")
            .and_then(|v| v.to_str().ok())
            .and_then(FileKind::from_header_str);

        if status != 200 {
            let body = resp
                .text()
                .await
                .map_err(|e| FileApiError::Network(e.to_string()))?;
            return Err(FileApiError::classify_http(
                status,
                Some(content_type.as_str()),
                &body,
            ));
        }

        // Guard against legacy server SPA HTML fallback returning 200 text/html without file headers.
        if is_html_content_type(Some(content_type.as_str()))
            && kind.is_none()
            && canonical_path.is_none()
        {
            return Err(FileApiError::UnsupportedServer);
        }

        let bytes = resp
            .bytes()
            .await
            .map_err(|e| FileApiError::Network(e.to_string()))?
            .to_vec();
        Ok(FileContentResponse {
            bytes,
            content_type,
            canonical_path,
            kind,
        })
    }

    pub async fn create_file_preview(
        &self,
        path: &str,
        cwd: Option<&str>,
        base_file: Option<&str>,
    ) -> std::result::Result<FilePreviewResponse, FileApiError> {
        let mut payload = serde_json::Map::new();
        payload.insert("path".into(), Value::String(path.to_string()));
        if let Some(c) = cwd.filter(|s| !s.is_empty()) {
            payload.insert("cwd".into(), Value::String(c.to_string()));
        }
        if let Some(b) = base_file.filter(|s| !s.is_empty()) {
            payload.insert("base_file".into(), Value::String(b.to_string()));
        }
        let resp = self
            .http
            .post(self.url("/api/files/preview"))
            .bearer_auth(&self.token)
            .json(&Value::Object(payload))
            .send()
            .await
            .map_err(|e| FileApiError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp
            .text()
            .await
            .map_err(|e| FileApiError::Network(e.to_string()))?;
        if status != 200 || !is_json_content_type(content_type.as_deref()) {
            return Err(FileApiError::classify_http(
                status,
                content_type.as_deref(),
                &body,
            ));
        }
        serde_json::from_str::<FilePreviewResponse>(&body)
            .map_err(|e| FileApiError::Network(format!("invalid preview JSON: {e}")))
    }

    pub async fn fetch_mcp_status(&self) -> McpServerStatus {
        let resp = match self
            .http
            .get(self.url("/api/mcp/status"))
            .bearer_auth(&self.token)
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(err) => return McpServerStatus::Error(err.to_string()),
        };
        let status = resp.status();
        if status.as_u16() == 404 {
            return McpServerStatus::Unsupported;
        }
        if !status.is_success() {
            return McpServerStatus::Error(format!("HTTP {status}"));
        }
        match resp.json::<McpStatusBody>().await {
            Ok(body) if body.enabled => McpServerStatus::Enabled {
                protocol_versions: body.protocol_versions,
                server: body.server,
            },
            Ok(body) => McpServerStatus::Disabled {
                server: body.server,
            },
            Err(err) => McpServerStatus::Error(err.to_string()),
        }
    }

    pub async fn fetch_launchers(&self) -> Result<Vec<LauncherItem>> {
        let resp = self
            .http
            .get(self.url("/api/launchers"))
            .bearer_auth(&self.token)
            .send()
            .await
            .context("GET /api/launchers failed")?;
        if !resp.status().is_success() {
            bail!("GET /api/launchers returned {}", resp.status());
        }
        let env: LaunchersEnvelope = resp.json().await?;
        Ok(env.launchers)
    }

    pub async fn fetch_agent_sessions(&self) -> Result<AgentSessionsResponse> {
        let resp = self
            .http
            .get(self.url("/api/agents/sessions"))
            .bearer_auth(&self.token)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Ok(AgentSessionsResponse::default());
        }
        Ok(resp.json().await.unwrap_or_default())
    }

    pub async fn fetch_pending(&self) -> Result<Vec<PendingRequestInfo>> {
        let resp = self
            .http
            .get(self.url("/api/agents/pending"))
            .bearer_auth(&self.token)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Ok(Vec::new());
        }
        let env: PendingEnvelope = resp.json().await.unwrap_or_default();
        Ok(env.pending)
    }

    pub async fn answer_pending(
        &self,
        pending_id: &str,
        decision: &str,
        message: Option<String>,
        updated_input: Option<Value>,
    ) -> Result<()> {
        let body = serde_json::json!({
            "pending_id": pending_id,
            "decision": decision,
            "message": message,
            "updated_input": updated_input,
        });
        let resp = self
            .http
            .post(self.url("/api/agents/answer"))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await?;
        if !resp.status().is_success() && resp.status().as_u16() != 409 {
            bail!("POST /api/agents/answer returned {}", resp.status());
        }
        Ok(())
    }

    pub async fn fetch_messages(
        &self,
        agent_id: &str,
        agent_session_id: &str,
        after: Option<&str>,
        before: Option<&str>,
    ) -> ChatWindow {
        let mut req = self.http.get(self.url("/api/agents/messages")).bearer_auth(&self.token).query(&[
            ("agent_id", agent_id),
            ("agent_session_id", agent_session_id),
        ]);
        if let Some(a) = after {
            req = req.query(&[("after", a)]);
        }
        if let Some(b) = before.filter(|s| !s.is_empty()) {
            req = req.query(&[("before", b)]);
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                resp.json::<ChatWindow>().await.unwrap_or(ChatWindow::Terminal {
                    reason: "parse-failed".into(),
                })
            }
            _ => ChatWindow::Terminal {
                reason: "unreadable".into(),
            },
        }
    }

    pub async fn fetch_history(
        &self,
        q: &str,
        agent_id: &str,
        offset: usize,
        refresh: bool,
    ) -> Result<HistoryPage> {
        let resp = self
            .http
            .get(self.url("/api/agents/history"))
            .bearer_auth(&self.token)
            .query(&[
                ("q", q),
                ("agent_id", agent_id),
                ("offset", &offset.to_string()),
                ("refresh", if refresh { "true" } else { "false" }),
            ])
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("GET /api/agents/history returned {}", resp.status());
        }
        Ok(resp.json().await?)
    }

    pub async fn fetch_history_messages(
        &self,
        agent_id: &str,
        agent_session_id: &str,
        before: Option<&str>,
    ) -> Result<ChatWindow> {
        let mut req = self
            .http
            .get(self.url("/api/agents/history/messages"))
            .bearer_auth(&self.token)
            .query(&[
                ("agent_id", agent_id),
                ("agent_session_id", agent_session_id),
            ]);
        if let Some(b) = before.filter(|s| !s.is_empty()) {
            req = req.query(&[("before", b)]);
        }
        let resp = req.send().await?;
        if !resp.status().is_success() {
            bail!("GET /api/agents/history/messages returned {}", resp.status());
        }
        Ok(resp.json().await?)
    }

    pub async fn open_history(
        &self,
        agent_id: &str,
        agent_session_id: &str,
    ) -> Result<HistoryOpenResponse> {
        let body = serde_json::json!({
            "agent_id": agent_id,
            "agent_session_id": agent_session_id,
        });
        let resp = self
            .http
            .post(self.url("/api/agents/history/open"))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("POST /api/agents/history/open returned {}", resp.status());
        }
        Ok(resp.json().await?)
    }

    pub async fn fetch_agents_status(&self) -> Result<Vec<AgentIntegrationStatus>> {
        let resp = self
            .http
            .get(self.url("/api/agents"))
            .bearer_auth(&self.token)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Ok(Vec::new());
        }
        let env: AgentsStatusEnvelope = resp.json().await.unwrap_or_default();
        Ok(env.agents)
    }

    pub async fn mutate_agent_hook(&self, agent_id: &str, action: &str) -> Result<()> {
        let path = format!("/api/agents/{agent_id}/{action}");
        let resp = self
            .http
            .post(self.url(&path))
            .bearer_auth(&self.token)
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("POST {path} returned {}", resp.status());
        }
        Ok(())
    }

    pub async fn fetch_cloud_status(&self) -> Result<CloudStatus> {
        let resp = self
            .http
            .get(self.url("/api/cloud/status"))
            .bearer_auth(&self.token)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Ok(CloudStatus::default());
        }
        Ok(resp.json().await.unwrap_or_default())
    }

    pub async fn upload_pasted_image(&self, bytes: Vec<u8>) -> Result<String> {
        #[derive(Deserialize)]
        struct PasteImageResp {
            path: String,
        }
        let resp = self
            .http
            .post(self.url("/api/paste-image"))
            .bearer_auth(&self.token)
            .body(bytes)
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("POST /api/paste-image returned {}", resp.status());
        }
        let parsed: PasteImageResp = resp.json().await?;
        Ok(parsed.path)
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    async fn serve_one_http_response(
        status_line: &str,
        body: &str,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let resp_str = format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let _ = sock.write_all(resp_str.as_bytes()).await;
            let _ = sock.shutdown().await;
            req
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn fetch_mcp_status_maps_enabled_disabled_404_and_errors() {
        let (base_ok, req_ok) = serve_one_http_response(
            "200 OK",
            r#"{"enabled":true,"protocol_versions":["2025-11-25","2025-06-18"],"endpoint":"/mcp"}"#,
        )
        .await;
        let client_ok = GateHttpClient::new(format!("{base_ok}/gateterm/"), "tok-123");
        let status_ok = client_ok.fetch_mcp_status().await;
        assert_eq!(
            status_ok,
            McpServerStatus::Enabled {
                protocol_versions: vec!["2025-11-25".to_string(), "2025-06-18".to_string()],
                server: None,
            }
        );
        let raw_req = req_ok.await.unwrap();
        assert!(raw_req.starts_with("GET /gateterm/api/mcp/status "));
        assert!(raw_req.to_ascii_lowercase().contains("authorization: bearer tok-123"));

        let (base_ok_srv, _) = serve_one_http_response(
            "200 OK",
            r#"{"enabled":true,"protocol_versions":["2025-11-25"],"endpoint":"/mcp","server":{"instance_id":"a1b2c3d4e5f64789a0b1c2d3e4f56789","name":"mac-build","hostname":"Mac-Studio.local","os":"macos","arch":"aarch64","port":7683,"description":"macOS arm64 iOS build"}}"#,
        )
        .await;
        assert_eq!(
            GateHttpClient::new(base_ok_srv, "tok-123")
                .fetch_mcp_status()
                .await,
            McpServerStatus::Enabled {
                protocol_versions: vec!["2025-11-25".to_string()],
                server: Some(McpServerIdentity {
                    instance_id: Some("a1b2c3d4e5f64789a0b1c2d3e4f56789".to_string()),
                    name: Some("mac-build".to_string()),
                    hostname: Some("Mac-Studio.local".to_string()),
                    os: Some("macos".to_string()),
                    arch: Some("aarch64".to_string()),
                    port: Some(7683),
                    description: Some("macOS arm64 iOS build".to_string()),
                }),
            }
        );

        let (base_dis, _) =
            serve_one_http_response("200 OK", r#"{"enabled":false,"protocol_versions":[]}"#).await;
        assert_eq!(
            GateHttpClient::new(base_dis, "tok-123")
                .fetch_mcp_status()
                .await,
            McpServerStatus::Disabled { server: None }
        );

        let (base_dis_srv, _) = serve_one_http_response(
            "200 OK",
            r#"{"enabled":false,"protocol_versions":["2025-11-25"],"endpoint":"/mcp","server":{"instance_id":"deadbeef","name":"win-box","os":"windows","arch":"x86_64"}}"#,
        )
        .await;
        assert_eq!(
            GateHttpClient::new(base_dis_srv, "tok-123")
                .fetch_mcp_status()
                .await,
            McpServerStatus::Disabled {
                server: Some(McpServerIdentity {
                    instance_id: Some("deadbeef".to_string()),
                    name: Some("win-box".to_string()),
                    hostname: None,
                    os: Some("windows".to_string()),
                    arch: Some("x86_64".to_string()),
                    port: None,
                    description: None,
                }),
            }
        );

        let (base_404, _) = serve_one_http_response("404 Not Found", "").await;
        assert_eq!(
            GateHttpClient::new(base_404, "tok-123")
                .fetch_mcp_status()
                .await,
            McpServerStatus::Unsupported
        );

        let (base_401, _) = serve_one_http_response("401 Unauthorized", "").await;
        assert!(matches!(
            GateHttpClient::new(base_401, "tok-123")
                .fetch_mcp_status()
                .await,
            McpServerStatus::Error(_)
        ));

        let (base_bad_json, _) = serve_one_http_response("200 OK", r#"{"oops":true}"#).await;
        assert!(matches!(
            GateHttpClient::new(base_bad_json, "tok-123")
                .fetch_mcp_status()
                .await,
            McpServerStatus::Error(_)
        ));

        let (base_malformed_server, _) = serve_one_http_response(
            "200 OK",
            r#"{"enabled":true,"protocol_versions":["2025-11-25"],"server":["not-an-object"]}"#,
        )
        .await;
        assert_eq!(
            GateHttpClient::new(base_malformed_server, "tok-123")
                .fetch_mcp_status()
                .await,
            McpServerStatus::Enabled {
                protocol_versions: vec!["2025-11-25".to_string()],
                server: None,
            }
        );
    }

    #[test]
    fn chat_window_transcript_distinguishes_older_cursor_presence() {
        let old_server: ChatWindow =
            serde_json::from_str(r#"{"source":"transcript","messages":[],"cursor":"c1"}"#)
                .unwrap();
        assert!(!old_server.history_supported());
        assert_eq!(old_server.older_cursor(), None);

        let at_beginning: ChatWindow = serde_json::from_str(
            r#"{"source":"transcript","messages":[],"cursor":"c1","older_cursor":null}"#,
        )
        .unwrap();
        assert!(at_beginning.history_supported());
        assert_eq!(at_beginning.older_cursor(), None);

        let has_older: ChatWindow = serde_json::from_str(
            r#"{"source":"transcript","messages":[],"cursor":"c1","older_cursor":"opaque-1"}"#,
        )
        .unwrap();
        assert!(has_older.history_supported());
        assert_eq!(has_older.older_cursor(), Some("opaque-1"));

        let term: ChatWindow =
            serde_json::from_str(r#"{"source":"terminal","reason":"unreadable"}"#).unwrap();
        assert!(!term.history_supported());
        assert_eq!(term.older_cursor(), None);
    }

    #[tokio::test]
    async fn fetch_history_messages_encodes_optional_before_query_param() {
        let body = r#"{"source":"transcript","messages":[],"cursor":"c1","older_cursor":null}"#;

        let (base_no_before, req_no_before) = serve_one_http_response("200 OK", body).await;
        let win = GateHttpClient::new(base_no_before, "tok")
            .fetch_history_messages("codex", "sess-1", None)
            .await
            .unwrap();
        assert!(win.history_supported());
        let raw_no_before = req_no_before.await.unwrap();
        let line_no_before = raw_no_before.lines().next().unwrap();
        assert!(line_no_before.contains("/api/agents/history/messages?"));
        assert!(line_no_before.contains("agent_id=codex"));
        assert!(line_no_before.contains("agent_session_id=sess-1"));
        assert!(!line_no_before.contains("before="));

        let (base_empty_before, req_empty_before) = serve_one_http_response("200 OK", body).await;
        GateHttpClient::new(base_empty_before, "tok")
            .fetch_history_messages("codex", "sess-1", Some(""))
            .await
            .unwrap();
        let raw_empty_before = req_empty_before.await.unwrap();
        assert!(!raw_empty_before.lines().next().unwrap().contains("before="));

        let (base_with_before, req_with_before) = serve_one_http_response("200 OK", body).await;
        GateHttpClient::new(base_with_before, "tok")
            .fetch_history_messages("codex", "sess-1", Some("cur/a+b"))
            .await
            .unwrap();
        let raw_with_before = req_with_before.await.unwrap();
        let line_with_before = raw_with_before.lines().next().unwrap();
        assert!(line_with_before.contains("before=cur%2Fa%2Bb"));
    }

    #[test]
    fn file_viewer_api_error_classify_http_maps_legacy_and_json_codes() {
        assert_eq!(
            FileApiError::classify_http(404, Some("text/html; charset=utf-8"), "<html>Not Found</html>"),
            FileApiError::UnsupportedServer
        );
        assert_eq!(
            FileApiError::classify_http(404, None, ""),
            FileApiError::UnsupportedServer
        );
        assert_eq!(
            FileApiError::classify_http(
                404,
                Some("application/json"),
                r#"{"error":"not_found","message":"missing"}"#
            ),
            FileApiError::NotFound {
                message: "missing".into()
            }
        );
        assert_eq!(
            FileApiError::classify_http(
                403,
                Some("application/json"),
                r#"{"error":"disabled","message":"disabled"}"#
            ),
            FileApiError::Disabled {
                message: "disabled".into()
            }
        );
        assert_eq!(
            FileApiError::classify_http(
                403,
                Some("application/json"),
                r#"{"error":"outside_allowed_roots","message":"denied"}"#
            ),
            FileApiError::OutsideAllowedRoots {
                message: "denied".into()
            }
        );
        assert_eq!(
            FileApiError::classify_http(
                403,
                Some("application/json"),
                r#"{"error":"permission_denied","message":"eacces"}"#
            ),
            FileApiError::PermissionDenied {
                message: "eacces".into()
            }
        );
        assert_eq!(
            FileApiError::classify_http(
                413,
                Some("application/json"),
                r#"{"error":"too_large","message":"too big","limit":4096}"#
            ),
            FileApiError::TooLarge {
                limit: Some(4096),
                message: "too big".into()
            }
        );
        assert_eq!(
            FileApiError::classify_http(
                415,
                Some("application/json"),
                r#"{"error":"binary","message":"binary"}"#
            ),
            FileApiError::Binary {
                message: "binary".into()
            }
        );
        assert_eq!(
            FileApiError::classify_http(
                400,
                Some("application/json"),
                r#"{"error":"is_directory","message":"dir"}"#
            ),
            FileApiError::IsDirectory {
                message: "dir".into()
            }
        );
    }

    #[test]
    fn file_viewer_agent_session_info_deserializes_optional_cwd() {
        let with_cwd: AgentSessionInfo = serde_json::from_str(
            r#"{"agent_id":"codex","agent_session_id":"s1","session":1,"state":"working","cwd":"/repo/app","supports_transcript":true}"#,
        )
        .unwrap();
        assert_eq!(with_cwd.cwd.as_deref(), Some("/repo/app"));

        let without_cwd: AgentSessionInfo = serde_json::from_str(
            r#"{"agent_id":"codex","agent_session_id":"s1","session":1,"state":"idle"}"#,
        )
        .unwrap();
        assert_eq!(without_cwd.cwd, None);
    }

    #[test]
    fn agent_session_info_leniently_deserializes_unread_done_and_progress() {
        let valid: AgentSessionInfo = serde_json::from_str(
            r#"{"agent_id":"claude-code","agent_session_id":"s1","session":1,"state":"working","unread_done":true,"progress":42}"#,
        )
        .unwrap();
        assert!(valid.unread_done);
        assert_eq!(valid.progress, Some(42));

        let zero_boundary: AgentSessionInfo = serde_json::from_str(
            r#"{"agent_id":"cargo","agent_session_id":"osc7501-1","session":1,"state":"working","progress":0}"#,
        )
        .unwrap();
        assert!(!zero_boundary.unread_done);
        assert_eq!(zero_boundary.progress, Some(0));

        let hundred_boundary: AgentSessionInfo = serde_json::from_str(
            r#"{"agent_id":"cargo","agent_session_id":"osc7501-1","session":1,"state":"working","progress":100}"#,
        )
        .unwrap();
        assert_eq!(hundred_boundary.progress, Some(100));

        let float_rounded: AgentSessionInfo = serde_json::from_str(
            r#"{"agent_id":"cargo","agent_session_id":"osc7501-1","session":1,"state":"working","progress":42.6}"#,
        )
        .unwrap();
        assert_eq!(float_rounded.progress, Some(43));

        for raw in [
            r#"{"agent_id":"a","agent_session_id":"s","session":1,"state":"working","unread_done":"yes","progress":true}"#,
            r#"{"agent_id":"a","agent_session_id":"s","session":1,"state":"working","unread_done":1,"progress":"50"}"#,
            r#"{"agent_id":"a","agent_session_id":"s","session":1,"state":"working","unread_done":null,"progress":101}"#,
            r#"{"agent_id":"a","agent_session_id":"s","session":1,"state":"working","progress":-5}"#,
            r#"{"agent_id":"a","agent_session_id":"s","session":1,"state":"working","progress":100.5}"#,
        ] {
            let parsed: AgentSessionInfo = serde_json::from_str(raw).unwrap();
            assert!(!parsed.unread_done, "expected false for {raw}");
            assert_eq!(parsed.progress, None, "expected None for {raw}");
        }
    }

    #[tokio::test]
    async fn file_viewer_api_meta_content_and_preview_roundtrip() {
        let meta_body = r#"{"path":"/srv/docs/a.md","name":"a.md","kind":"markdown","mime":"text/markdown; charset=utf-8","size":12,"modified_at":1700000000,"previewable":true,"reason":null}"#;
        let (base_meta, req_meta) = serve_one_http_response("200 OK", meta_body).await;
        let meta = GateHttpClient::new(base_meta, "tok-abc")
            .fetch_file_meta("docs/a.md", Some("/srv"), Some("/srv/README.md"))
            .await
            .unwrap();
        assert_eq!(meta.path, "/srv/docs/a.md");
        assert_eq!(meta.kind, FileKind::Markdown);
        assert!(meta.previewable);
        let raw_meta = req_meta.await.unwrap();
        assert!(raw_meta.to_ascii_lowercase().contains("authorization: bearer tok-abc"));
        let meta_line = raw_meta.lines().next().unwrap();
        assert!(meta_line.contains("/api/files/meta?"));
        assert!(meta_line.contains("path=docs%2Fa.md"));
        assert!(meta_line.contains("cwd=%2Fsrv"));
        assert!(meta_line.contains("base_file=%2Fsrv%2FREADME.md"));

        let preview_body = r#"{"ticket":"abc123","entry_url":"/preview/abc123/report.html","path":"/srv/report.html","name":"report.html","kind":"html","expires_in_secs":600}"#;
        let (base_prev, req_prev) = serve_one_http_response("200 OK", preview_body).await;
        let prev = GateHttpClient::new(base_prev, "tok-abc")
            .create_file_preview("report.html", Some("/srv"), None)
            .await
            .unwrap();
        assert_eq!(prev.ticket, "abc123");
        assert_eq!(prev.entry_url, "/preview/abc123/report.html");
        let raw_prev = req_prev.await.unwrap();
        assert!(raw_prev.starts_with("POST /api/files/preview "));
        assert!(raw_prev.to_ascii_lowercase().contains("authorization: bearer tok-abc"));

        // fetch_file_content decodes percent-encoded X-Gateterm-File-Path and X-Gateterm-File-Kind
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let body = b"hello\nworld\n";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nX-Gateterm-File-Path: /srv/%E8%AE%BE%E8%AE%A1/a.txt\r\nX-Gateterm-File-Kind: text\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.write_all(body).await;
            let _ = sock.shutdown().await;
        });
        let content = GateHttpClient::new(format!("http://{addr}"), "tok-abc")
            .fetch_file_content("a.txt", Some("/srv"), None)
            .await
            .unwrap();
        assert_eq!(content.bytes, b"hello\nworld\n");
        assert_eq!(content.canonical_path.as_deref(), Some("/srv/设计/a.txt"));
        assert_eq!(content.kind, Some(FileKind::Text));
        srv.await.unwrap();

        // Legacy server SPA HTML fallback returning 200 text/html without X-Gateterm-File-* headers
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let srv2 = tokio::spawn(async move {
            let (mut sock, _) = listener2.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let body = "<!doctype html><html><body>SPA</body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        });
        let legacy_err = GateHttpClient::new(format!("http://{addr2}"), "tok-abc")
            .fetch_file_content("a.txt", Some("/srv"), None)
            .await
            .unwrap_err();
        assert_eq!(legacy_err, FileApiError::UnsupportedServer);
        srv2.await.unwrap();
    }
}
