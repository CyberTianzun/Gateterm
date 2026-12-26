use std::fmt;
use std::fmt::Write as _;
use std::time::Duration;

use reqwest::header::CONTENT_TYPE;
use reqwest::StatusCode;
use serde_json::{json, Value};

use crate::mcp::cli::target::ResolvedTarget;
use crate::mcp::service::MAX_WAIT_MS;

const WAIT_GRACE_SECS: u64 = 15;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallOutput {
    pub is_error: bool,
    pub text: String,
    pub structured: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    Message(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ClientError {}

pub struct McpHttpClient {
    http: reqwest::Client,
    target: ResolvedTarget,
    timeout_secs: u64,
}

impl McpHttpClient {
    pub fn new(target: ResolvedTarget, timeout_secs: u64) -> anyhow::Result<Self> {
        let mut builder = reqwest::Client::builder();
        if target.bypass_proxy {
            builder = builder.no_proxy();
        }
        let http = builder.build()?;
        Ok(Self {
            http,
            target,
            timeout_secs: timeout_secs.max(1),
        })
    }

    pub fn effective_timeout(base_timeout_secs: u64, wait_ms: Option<u64>) -> Duration {
        let base = base_timeout_secs.max(1);
        let secs = match wait_ms {
            Some(ms) if ms > 0 => {
                let wait_secs = ms.min(MAX_WAIT_MS) / 1000;
                base.max(wait_secs + WAIT_GRACE_SECS)
            }
            _ => base,
        };
        Duration::from_secs(secs)
    }

    fn sanitize(&self, text: &str) -> String {
        if !self.target.token.is_empty() && text.contains(&self.target.token) {
            text.replace(&self.target.token, "<redacted>")
        } else {
            text.to_string()
        }
    }

    fn map_transport_error(
        &self,
        endpoint: &str,
        timeout: Duration,
        err: reqwest::Error,
    ) -> ClientError {
        if err.is_timeout() {
            return ClientError::Message(format!(
                "request to {endpoint} timed out after {}s",
                timeout.as_secs()
            ));
        }
        if err.is_connect() {
            return ClientError::Message(
                self.sanitize(&format!("failed to connect to {endpoint}: {err}")),
            );
        }
        ClientError::Message(self.sanitize(&format!("request to {endpoint} failed: {err}")))
    }

    fn map_http_error(endpoint: &str, status: StatusCode) -> ClientError {
        let msg = match status {
            StatusCode::UNAUTHORIZED => format!(
                "HTTP 401 Unauthorized from {endpoint}: authentication failed; check --token or GATETERM_TOKEN"
            ),
            StatusCode::FORBIDDEN => format!(
                "HTTP 403 Forbidden from {endpoint}: MCP endpoint is disabled or forbidden; ensure [mcp].enabled = true in config.toml"
            ),
            StatusCode::NOT_FOUND => format!(
                "HTTP 404 Not Found from {endpoint}: target server may be an older version that does not support /mcp, or the base URL path is incorrect"
            ),
            other => {
                let reason = other.canonical_reason().unwrap_or("HTTP error");
                format!("HTTP {} {} from {endpoint}", other.as_u16(), reason)
            }
        };
        ClientError::Message(msg)
    }

    pub async fn status(&self) -> Result<Value, ClientError> {
        let timeout = Self::effective_timeout(self.timeout_secs, None);
        let resp = self
            .http
            .get(&self.target.status_url)
            .bearer_auth(&self.target.token)
            .header(CONTENT_TYPE, "application/json")
            .timeout(timeout)
            .send()
            .await
            .map_err(|err| self.map_transport_error(&self.target.status_url, timeout, err))?;

        let status = resp.status();
        if !status.is_success() {
            return Err(Self::map_http_error(&self.target.status_url, status));
        }

        let bytes = resp
            .bytes()
            .await
            .map_err(|err| self.map_transport_error(&self.target.status_url, timeout, err))?;

        serde_json::from_slice(&bytes).map_err(|_| {
            ClientError::Message(format!(
                "invalid JSON response from {}: expected JSON payload",
                self.target.status_url
            ))
        })
    }

    async fn rpc(
        &self,
        method: &str,
        params: Value,
        wait_ms: Option<u64>,
    ) -> Result<Value, ClientError> {
        let timeout = Self::effective_timeout(self.timeout_secs, wait_ms);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });

        let resp = self
            .http
            .post(&self.target.mcp_url)
            .bearer_auth(&self.target.token)
            .header(CONTENT_TYPE, "application/json")
            .timeout(timeout)
            .json(&payload)
            .send()
            .await
            .map_err(|err| self.map_transport_error(&self.target.mcp_url, timeout, err))?;

        let status = resp.status();
        if !status.is_success() {
            return Err(Self::map_http_error(&self.target.mcp_url, status));
        }

        let bytes = resp
            .bytes()
            .await
            .map_err(|err| self.map_transport_error(&self.target.mcp_url, timeout, err))?;

        let body: Value = serde_json::from_slice(&bytes).map_err(|_| {
            ClientError::Message(format!(
                "invalid JSON response from {}: expected JSON-RPC payload",
                self.target.mcp_url
            ))
        })?;

        if let Some(err_obj) = body.get("error").filter(|v| !v.is_null()) {
            let code = err_obj.get("code").and_then(Value::as_i64).unwrap_or(-1);
            let message = err_obj
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown MCP error");
            return Err(ClientError::Message(
                self.sanitize(&format!("MCP error ({code}): {message}")),
            ));
        }

        body.get("result").cloned().ok_or_else(|| {
            ClientError::Message(format!(
                "invalid JSON-RPC response from {}: missing result field",
                self.target.mcp_url
            ))
        })
    }

    pub async fn list_tools(&self) -> Result<Value, ClientError> {
        self.rpc("tools/list", json!({}), None).await
    }

    pub async fn call_tool(
        &self,
        name: &str,
        arguments: Value,
        wait_ms: Option<u64>,
    ) -> Result<ToolCallOutput, ClientError> {
        let result = self
            .rpc(
                "tools/call",
                json!({
                    "name": name,
                    "arguments": arguments,
                }),
                wait_ms,
            )
            .await?;

        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let text = result
            .get("content")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter(|item| item.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|item| item.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();

        let structured = result
            .get("structuredContent")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or(result);

        Ok(ToolCallOutput {
            is_error,
            text,
            structured,
        })
    }
}

pub fn format_status_text(base_url: &str, status_json: &Value) -> String {
    let server = status_json.get("server");
    let name = server
        .and_then(|s| s.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("gateterm");
    let os = server.and_then(|s| s.get("os")).and_then(Value::as_str);
    let arch = server.and_then(|s| s.get("arch")).and_then(Value::as_str);
    let port = server.and_then(|s| s.get("port")).and_then(Value::as_u64);
    let instance_id = server
        .and_then(|s| s.get("instance_id"))
        .and_then(Value::as_str);
    let description = server
        .and_then(|s| s.get("description"))
        .and_then(Value::as_str);

    let enabled = status_json
        .get("enabled")
        .and_then(Value::as_bool)
        .map(|b| if b { "true" } else { "false" })
        .unwrap_or("unknown");

    let endpoint_path = status_json
        .get("endpoint")
        .and_then(Value::as_str)
        .unwrap_or("/mcp");
    let endpoint = format!("{}{}", base_url.trim_end_matches('/'), endpoint_path);

    let mut out = String::new();
    let _ = write!(out, "Node: {name}");
    if let (Some(os), Some(arch)) = (os, arch) {
        let _ = write!(out, " ({os}/{arch}");
        if let Some(port) = port {
            let _ = write!(out, ", port {port}");
        }
        out.push(')');
    } else if let Some(port) = port {
        let _ = write!(out, " (port {port})");
    }

    if let Some(id) = instance_id {
        let _ = write!(out, "\nInstance: {id}");
    }
    let _ = write!(out, "\nEndpoint: {endpoint}");
    let _ = write!(out, "\nMCP enabled: {enabled}");

    if let Some(versions) = status_json
        .get("protocol_versions")
        .and_then(Value::as_array)
    {
        let joined: Vec<&str> = versions.iter().filter_map(Value::as_str).collect();
        if !joined.is_empty() {
            let _ = write!(out, "\nProtocols: {}", joined.join(", "));
        }
    }

    if let Some(desc) = description {
        if !desc.is_empty() {
            let _ = write!(out, "\nDescription: {desc}");
        }
    }

    out
}

pub fn format_tools_text(tools_result: &Value) -> String {
    let Some(tools) = tools_result.get("tools").and_then(Value::as_array) else {
        return "No MCP tools available.".to_string();
    };
    if tools.is_empty() {
        return "No MCP tools available.".to_string();
    }

    let mut lines = Vec::with_capacity(tools.len());
    for tool in tools {
        let name = tool
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("<unnamed>");
        let desc = tool
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("");
        let required: Vec<&str> = tool
            .get("inputSchema")
            .and_then(|s| s.get("required"))
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        let mut line = name.to_string();
        if !required.is_empty() {
            let _ = write!(line, " (required: {})", required.join(", "));
        }
        if !desc.is_empty() {
            let _ = write!(line, " — {desc}");
        }
        lines.push(line);
    }

    lines.join("\n")
}

pub fn render_tool_output(output: &ToolCallOutput, json_mode: bool) -> (String, bool) {
    if json_mode {
        if output.is_error {
            let payload = json!({
                "isError": true,
                "error": output.text,
            });
            let rendered =
                serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
            (rendered, true)
        } else {
            let rendered = serde_json::to_string_pretty(&output.structured)
                .unwrap_or_else(|_| output.structured.to_string());
            (rendered, false)
        }
    } else if !output.text.is_empty() {
        (output.text.clone(), output.is_error)
    } else {
        let rendered = serde_json::to_string_pretty(&output.structured)
            .unwrap_or_else(|_| output.structured.to_string());
        (rendered, output.is_error)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::http::{header, HeaderMap, StatusCode, Uri};
    use axum::response::IntoResponse;
    use axum::routing::any;
    use axum::Router;
    use serde_json::json;

    use super::*;
    use crate::app::AppState;

    fn test_state(token: &str, mcp_enabled: bool, name: &str) -> AppState {
        AppState {
            manager: crate::session::manager::SessionManager::new(1 << 20, Default::default()),
            token: token.to_string(),
            launchers: Arc::new(Vec::new()),
            listen_port: 0,
            agents: Default::default(),
            agent_sessions: Arc::new(crate::agent::store::AgentSessionStore::new()),
            cloud: Default::default(),
            web_title: Default::default(),
            mcp: crate::config::McpConfig {
                enabled: mcp_enabled,
                name: Some(name.to_string()),
                description: Some("test node".to_string()),
            },
            files: Default::default(),
            preview_tickets: Arc::new(crate::files::tickets::PreviewTicketStore::new()),
        }
    }

    fn target_for(addr: std::net::SocketAddr, token: &str) -> ResolvedTarget {
        let base_url = format!("http://{addr}");
        ResolvedTarget {
            mcp_url: format!("{base_url}/mcp"),
            status_url: format!("{base_url}/api/mcp/status"),
            base_url,
            token: token.to_string(),
            bypass_proxy: true,
        }
    }

    #[test]
    fn effective_timeout_extends_for_wait_ms() {
        assert_eq!(
            McpHttpClient::effective_timeout(30, None),
            Duration::from_secs(30)
        );
        assert_eq!(
            McpHttpClient::effective_timeout(5, Some(0)),
            Duration::from_secs(5)
        );
        assert_eq!(
            McpHttpClient::effective_timeout(5, Some(15_000)),
            Duration::from_secs(30)
        );
        assert_eq!(
            McpHttpClient::effective_timeout(5, Some(99_000)),
            Duration::from_secs(30)
        );
        assert_eq!(
            McpHttpClient::effective_timeout(60, Some(5_000)),
            Duration::from_secs(60)
        );
        assert_eq!(
            McpHttpClient::effective_timeout(0, None),
            Duration::from_secs(1)
        );
    }

    #[tokio::test]
    async fn client_calls_status_tools_and_mcp_tools_end_to_end() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut state = test_state("secret-cli-tok", true, "cli-test-node");
        state.listen_port = addr.port();
        let expected_instance_id = state.manager.instance_id().to_string();
        let server = tokio::spawn(async move {
            let _ = crate::app::serve(listener, state).await;
        });

        let target = target_for(addr, "secret-cli-tok");
        let base_url = target.base_url.clone();
        let client = McpHttpClient::new(target, 30).unwrap();

        // 1. status()
        let status_json = client.status().await.unwrap();
        assert_eq!(status_json["enabled"], true);
        assert_eq!(status_json["server"]["instance_id"], expected_instance_id);
        let status_text = format_status_text(&base_url, &status_json);
        assert!(
            status_text.contains("cli-test-node"),
            "status text missing node name: {status_text}"
        );
        assert!(
            status_text.contains(&format!("{base_url}/mcp")),
            "status text missing endpoint: {status_text}"
        );
        assert!(
            !status_text.contains("secret-cli-tok"),
            "status text leaked token: {status_text}"
        );

        // 2. list_tools()
        let tools_result = client.list_tools().await.unwrap();
        let tools_arr = tools_result["tools"].as_array().unwrap();
        assert_eq!(tools_arr.len(), 8);
        let tools_text = format_tools_text(&tools_result);
        for name in [
            "list_sessions",
            "list_launchers",
            "new_session",
            "read_session",
            "send_input",
            "kill_session",
            "list_pending_approvals",
            "answer_approval",
        ] {
            assert!(
                tools_text.contains(name),
                "tools text missing tool {name}: {tools_text}"
            );
        }
        assert!(
            tools_text.contains("session_id"),
            "tools text missing required param session_id: {tools_text}"
        );
        assert!(
            tools_text.contains("pending_id") && tools_text.contains("decision"),
            "tools text missing required params for answer_approval: {tools_text}"
        );

        // 3. call_tool("list_sessions", {})
        let list_out = client
            .call_tool("list_sessions", json!({}), None)
            .await
            .unwrap();
        assert!(!list_out.is_error);
        assert!(
            list_out.text.contains("cli-test-node"),
            "unexpected list_sessions text: {}",
            list_out.text
        );
        assert_eq!(list_out.structured["sessions"], json!([]));
        let (rendered_text, is_err_text) = render_tool_output(&list_out, false);
        assert!(!is_err_text);
        assert_eq!(rendered_text, list_out.text);
        let (rendered_json, is_err_json) = render_tool_output(&list_out, true);
        assert!(!is_err_json);
        let parsed_ok: Value = serde_json::from_str(&rendered_json).unwrap();
        assert_eq!(parsed_ok["sessions"], json!([]));

        // 4. call_tool("read_session", { session_id: 9999 }) -> tool-level error
        let err_out = client
            .call_tool("read_session", json!({ "session_id": 9999 }), None)
            .await
            .unwrap();
        assert!(err_out.is_error);
        assert!(
            !err_out.text.is_empty(),
            "expected non-empty error text for missing session"
        );
        let (err_rendered_text, err_flag_text) = render_tool_output(&err_out, false);
        assert!(err_flag_text);
        assert_eq!(err_rendered_text, err_out.text);

        let (err_rendered_json, err_flag_json) = render_tool_output(&err_out, true);
        assert!(err_flag_json);
        let parsed_err: Value = serde_json::from_str(&err_rendered_json).unwrap();
        assert_eq!(parsed_err["isError"], true);
        assert_eq!(parsed_err["error"], err_out.text);

        server.abort();
    }

    #[tokio::test]
    async fn client_maps_401_403_404_and_non_json_proxy_errors_without_leaking_token() {
        // A. Wrong token -> 401 without leaking token
        let listener_ok = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_ok = listener_ok.local_addr().unwrap();
        let state_ok = test_state("real-secret-tok", true, "auth-node");
        let server_ok = tokio::spawn(async move {
            let _ = crate::app::serve(listener_ok, state_ok).await;
        });

        let bad_client = McpHttpClient::new(target_for(addr_ok, "wrong-secret-tok"), 10).unwrap();
        let ClientError::Message(err_401) = bad_client.status().await.unwrap_err();
        assert!(err_401.contains("401"), "expected 401 in error: {err_401}");
        assert!(
            !err_401.contains("wrong-secret-tok"),
            "401 error leaked wrong token: {err_401}"
        );
        assert!(
            !err_401.contains("real-secret-tok"),
            "401 error leaked real token: {err_401}"
        );

        let ClientError::Message(err_401_mcp) = bad_client.list_tools().await.unwrap_err();
        assert!(
            err_401_mcp.contains("401"),
            "expected 401 in /mcp error: {err_401_mcp}"
        );
        assert!(
            !err_401_mcp.contains("wrong-secret-tok"),
            "401 /mcp error leaked token: {err_401_mcp}"
        );
        server_ok.abort();

        // B. Server with mcp.enabled = false -> 403 mentioning [mcp].enabled
        let listener_off = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_off = listener_off.local_addr().unwrap();
        let state_off = test_state("secret-off-tok", false, "disabled-node");
        let server_off = tokio::spawn(async move {
            let _ = crate::app::serve(listener_off, state_off).await;
        });

        let off_client = McpHttpClient::new(target_for(addr_off, "secret-off-tok"), 10).unwrap();
        let ClientError::Message(err_403) = off_client.list_tools().await.unwrap_err();
        assert!(err_403.contains("403"), "expected 403 in error: {err_403}");
        assert!(
            err_403.contains("[mcp].enabled"),
            "expected [mcp].enabled guidance in 403 error: {err_403}"
        );
        assert!(
            !err_403.contains("secret-off-tok"),
            "403 error leaked token: {err_403}"
        );
        server_off.abort();

        // C. Mock HTTP server returning 404 on /mcp -> older server version guidance
        // Also assert request headers: Bearer auth, JSON Content-Type, no Origin, no query.
        let listener_404 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_404 = listener_404.local_addr().unwrap();
        let app_404 = Router::new().route(
            "/mcp",
            any(|headers: HeaderMap, uri: Uri| async move {
                assert_eq!(
                    headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok()),
                    Some("Bearer tok-404")
                );
                assert_eq!(
                    headers
                        .get(header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok()),
                    Some("application/json")
                );
                assert!(headers.get(header::ORIGIN).is_none());
                assert!(uri.query().is_none());
                (StatusCode::NOT_FOUND, "not found").into_response()
            }),
        );
        let server_404 = tokio::spawn(async move {
            let _ = axum::serve(listener_404, app_404).await;
        });

        let client_404 = McpHttpClient::new(target_for(addr_404, "tok-404"), 10).unwrap();
        let ClientError::Message(err_404) = client_404.list_tools().await.unwrap_err();
        assert!(err_404.contains("404"), "expected 404 in error: {err_404}");
        assert!(
            err_404.to_ascii_lowercase().contains("older") && err_404.contains("/mcp"),
            "expected older server /mcp guidance in 404 error: {err_404}"
        );
        assert!(
            !err_404.contains("tok-404"),
            "404 error leaked token: {err_404}"
        );
        server_404.abort();

        // D. Mock HTTP server returning 502 Bad Gateway with HTML body -> concise error, no HTML/token
        let listener_502 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_502 = listener_502.local_addr().unwrap();
        let app_502 = Router::new().route(
            "/mcp",
            any(|| async {
                (
                    StatusCode::BAD_GATEWAY,
                    [(header::CONTENT_TYPE, "text/html")],
                    "<html><body>Bad Gateway</body></html>",
                )
                    .into_response()
            }),
        );
        let server_502 = tokio::spawn(async move {
            let _ = axum::serve(listener_502, app_502).await;
        });

        let client_502 = McpHttpClient::new(target_for(addr_502, "tok-502"), 10).unwrap();
        let ClientError::Message(err_502) = client_502
            .call_tool("list_sessions", json!({}), None)
            .await
            .unwrap_err();
        assert!(err_502.contains("502"), "expected 502 in error: {err_502}");
        assert!(
            !err_502.contains("<html") && !err_502.contains("<body"),
            "502 error dumped raw HTML: {err_502}"
        );
        assert!(
            !err_502.contains("tok-502"),
            "502 error leaked token: {err_502}"
        );
        server_502.abort();

        // E. Mock MCP tool response with explicit `"structuredContent": null` falls back to full result object.
        let listener_null = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_null = listener_null.local_addr().unwrap();
        let app_null = Router::new().route(
            "/mcp",
            any(|| async {
                axum::Json(json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": {
                        "content": [{ "type": "text", "text": "plain fallback" }],
                        "structuredContent": null,
                        "isError": false
                    }
                }))
            }),
        );
        let server_null = tokio::spawn(async move {
            let _ = axum::serve(listener_null, app_null).await;
        });

        let client_null = McpHttpClient::new(target_for(addr_null, "tok-null"), 10).unwrap();
        let out_null = client_null
            .call_tool("custom_tool", json!({}), None)
            .await
            .unwrap();
        assert!(!out_null.is_error);
        assert_eq!(out_null.text, "plain fallback");
        assert!(
            out_null.structured.is_object(),
            "expected full result object fallback when structuredContent is null, got: {}",
            out_null.structured
        );
        assert_eq!(out_null.structured["content"][0]["text"], "plain fallback");
        server_null.abort();
    }
}
