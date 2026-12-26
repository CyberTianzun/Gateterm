use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::config::Config;
use crate::mcp::cli::client::{
    format_status_text, format_tools_text, render_tool_output, McpHttpClient,
};
use crate::mcp::cli::target::{resolve_target, TargetEnv, TargetError, TargetInputs};
use crate::mcp::discovery::{
    discover_live_instances, discover_live_instances_in, InstanceKind, InstanceRecord,
};

pub mod client;
pub mod target;

#[derive(Parser, Debug, Clone)]
#[command(
    about = "Control local or remote Gateterm terminal sessions via MCP",
    after_long_help = "Environment variables:\n  \
        GATETERM_URL            Default target URL when --url/--port/--instance are not given\n  \
        GATETERM_TOKEN          Default Bearer token for --url or GATETERM_URL\n  \
        GATETERM_SERVER_ID      Auto-selects the matching local host instance inside a Gateterm PTY\n  \
        GATETERM_INSTANCES_DIR  Override local instance discovery directory\n\n\
        Examples:\n  \
          <binary> cli instances\n  \
          <binary> cli status\n  \
          <binary> cli list-sessions\n  \
          <binary> cli read-session 1\n  \
          <binary> cli send-input 1 --text \"git status\" --enter --wait-ms 2000\n  \
          <binary> cli --url http://192.168.1.10:7683/#token=<TOK> ls\n\n\
        Windows note: desktop GUI binaries return to the cmd.exe prompt immediately unless stdout is piped/redirected or run via `gateterm-server cli`."
)]
pub struct CliArgs {
    /// Target Gateterm URL (http(s)/ws(s), optional /mcp or /ws suffix, optional #token= or ?token=).
    #[arg(long, global = true)]
    pub url: Option<String>,

    /// Bearer token (overrides URL-embedded token and GATETERM_TOKEN).
    #[arg(long, global = true)]
    pub token: Option<String>,

    /// Target local instance by listening port.
    #[arg(long, global = true)]
    pub port: Option<u16>,

    /// Target local instance by instance_id (exact or unique prefix) or node name.
    #[arg(long, global = true)]
    pub instance: Option<String>,

    /// Override config.toml path (fallback only when no live local instance is discovered).
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    /// Output machine-readable JSON instead of plain text.
    #[arg(long, global = true)]
    pub json: bool,

    /// HTTP request timeout in seconds (automatically extended for send-input --wait-ms).
    #[arg(long, global = true, default_value_t = 30)]
    pub timeout: u64,

    #[command(subcommand)]
    pub cmd: CliCmd,
}

impl CliArgs {
    /// Merges top-level `gateterm-server` flags (`--config`, `--port`, `--token`) when the
    /// corresponding `cli` flag was not explicitly provided.
    pub fn apply_top_level_fallbacks(
        &mut self,
        config: Option<PathBuf>,
        port: Option<u16>,
        token: Option<String>,
    ) {
        if self.config.is_none() {
            self.config = config;
        }
        if self.port.is_none() {
            self.port = port;
        }
        if self.token.is_none() {
            self.token = token;
        }
    }
}

#[derive(clap::Args, Debug, Clone)]
pub struct SessionIdArg {
    /// Target terminal session ID.
    #[arg(value_name = "SESSION_ID")]
    pub positional: Option<u64>,

    /// Target terminal session ID (alternative to positional SESSION_ID).
    #[arg(long = "session-id", value_name = "SESSION_ID")]
    pub flag: Option<u64>,
}

impl SessionIdArg {
    pub fn resolve(&self) -> Result<u64, TargetError> {
        match (self.positional, self.flag) {
            (Some(_), Some(_)) => Err(TargetError::Usage(
                "cannot specify both positional <SESSION_ID> and --session-id".into(),
            )),
            (None, None) => Err(TargetError::Usage(
                "missing required session ID; pass <SESSION_ID> or --session-id <SESSION_ID>"
                    .into(),
            )),
            (Some(id), None) | (None, Some(id)) => Ok(id),
        }
    }
}

#[derive(clap::Args, Debug, Clone)]
pub struct PendingIdArg {
    /// Target pending approval request ID.
    #[arg(value_name = "PENDING_ID")]
    pub positional: Option<String>,

    /// Target pending approval request ID (alternative to positional PENDING_ID).
    #[arg(long = "pending-id", value_name = "PENDING_ID")]
    pub flag: Option<String>,
}

impl PendingIdArg {
    pub fn resolve(&self) -> Result<String, TargetError> {
        match (self.positional.as_deref(), self.flag.as_deref()) {
            (Some(_), Some(_)) => Err(TargetError::Usage(
                "cannot specify both positional <PENDING_ID> and --pending-id".into(),
            )),
            (None, None) => Err(TargetError::Usage(
                "missing required pending ID; pass <PENDING_ID> or --pending-id <PENDING_ID>"
                    .into(),
            )),
            (Some(id), None) | (None, Some(id)) => {
                let trimmed = id.trim();
                if trimmed.is_empty() {
                    return Err(TargetError::Usage("pending ID must not be empty".into()));
                }
                Ok(trimmed.to_string())
            }
        }
    }
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    Allow,
    Deny,
}

impl ApprovalDecision {
    fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }
}

#[derive(Subcommand, Debug, Clone)]
pub enum CliCmd {
    /// List live local Gateterm instances discovered on this machine (offline, never prints tokens).
    #[command(name = "instances", visible_alias = "ls-instances")]
    Instances,

    /// Query GET /api/mcp/status for node identity, MCP status, and protocol versions.
    #[command(name = "status")]
    Status,

    /// Query POST /mcp (tools/list) for all tools supported by the target server.
    #[command(name = "tools")]
    Tools,

    /// Call any MCP tool by name with a JSON arguments object (escape hatch for newer servers).
    #[command(name = "call")]
    Call {
        /// MCP tool name (e.g. list_sessions).
        tool: String,
        /// JSON object of tool arguments, or '-' to read JSON from stdin.
        #[arg(long, default_value = "{}")]
        args: String,
    },

    /// List active terminal sessions and hosted coding agents.
    #[command(name = "list-sessions", visible_aliases = ["list_sessions", "ls"])]
    ListSessions,

    /// List available terminal session launchers.
    #[command(name = "list-launchers", visible_alias = "list_launchers")]
    ListLaunchers,

    /// Create and start a new PTY terminal session.
    #[command(name = "new-session", visible_alias = "new_session")]
    NewSession {
        /// Optional display name for the session.
        #[arg(long)]
        name: Option<String>,
        /// Optional launcher ID from list-launchers.
        #[arg(long = "launcher-id", visible_alias = "launcher")]
        launcher_id: Option<String>,
        /// Optional working directory path.
        #[arg(long)]
        cwd: Option<String>,
        /// Optional argv to execute instead of the default shell (pass after `--`).
        #[arg(last = true)]
        command: Vec<String>,
    },

    /// Read a non-intrusive plain-text snapshot of a terminal session screen.
    #[command(name = "read-session", visible_aliases = ["read_session", "read"])]
    ReadSession {
        #[command(flatten)]
        session: SessionIdArg,
        /// Optional scrollback lines above the visible screen (0..=500).
        #[arg(long = "scrollback-lines", visible_alias = "scrollback", default_value_t = 0)]
        scrollback_lines: usize,
    },

    /// Write text and/or named keys into a terminal session.
    #[command(name = "send-input", visible_aliases = ["send_input", "send"])]
    SendInput {
        #[command(flatten)]
        session: SessionIdArg,
        /// UTF-8 text to write before keys.
        #[arg(long)]
        text: Option<String>,
        /// Read UTF-8 text verbatim from stdin (mutually exclusive with --text).
        #[arg(long)]
        stdin: bool,
        /// Named key to send after text (repeatable, e.g. --key Ctrl+C --key Enter).
        #[arg(long = "key", visible_alias = "keys")]
        keys: Vec<String>,
        /// Append Enter (CR) after text and keys.
        #[arg(long)]
        enter: bool,
        /// Milliseconds to wait for output to settle (0..=15000); returns screen when > 0.
        #[arg(long = "wait-ms", visible_alias = "wait", default_value_t = 0)]
        wait_ms: u64,
    },

    /// Terminate a terminal session and its PTY child process.
    #[command(name = "kill-session", visible_aliases = ["kill_session", "kill"])]
    KillSession {
        #[command(flatten)]
        session: SessionIdArg,
    },

    /// List pending hosted coding-agent tool approval requests.
    #[command(
        name = "list-pending-approvals",
        visible_aliases = ["list_pending_approvals", "pending"]
    )]
    ListPendingApprovals {
        /// Optional terminal session ID filter.
        #[arg(long = "session-id")]
        session_id: Option<u64>,
    },

    /// Allow or deny a pending hosted coding-agent approval request.
    #[command(name = "answer-approval", visible_aliases = ["answer_approval", "answer"])]
    AnswerApproval {
        #[command(flatten)]
        pending: PendingIdArg,
        /// Approval decision ("allow" or "deny").
        #[arg(long, value_enum)]
        decision: ApprovalDecision,
        /// Optional explanation or denial reason sent back to the agent.
        #[arg(long)]
        message: Option<String>,
        /// Optional updated tool input JSON object when allowing with modified arguments.
        #[arg(long = "updated-input")]
        updated_input: Option<String>,
    },
}

#[derive(Serialize)]
struct SafeInstanceSummary<'a> {
    instance_id: &'a str,
    pid: u32,
    kind: InstanceKind,
    url: &'a str,
    listen: &'a str,
    port: u16,
    name: &'a str,
    updated_at: u64,
    current: bool,
}

enum PreparedAction {
    Status,
    Tools,
    ToolCall {
        name: String,
        arguments: Value,
        wait_ms: Option<u64>,
    },
}

fn short_instance_id(id: &str) -> &str {
    match id.char_indices().nth(8) {
        Some((idx, _)) => &id[..idx],
        None => id,
    }
}

fn write_output(w: &mut impl Write, text: &str) {
    if text.is_empty() {
        return;
    }
    if text.ends_with('\n') {
        let _ = w.write_all(text.as_bytes());
    } else {
        let _ = writeln!(w, "{text}");
    }
}

fn parse_json_object(raw: &str, flag_name: &str) -> Result<Value, TargetError> {
    let val: Value = serde_json::from_str(raw)
        .map_err(|err| TargetError::Usage(format!("invalid JSON for {flag_name}: {err}")))?;
    if !val.is_object() {
        return Err(TargetError::Usage(format!(
            "{flag_name} must be a JSON object"
        )));
    }
    Ok(val)
}

fn prepare_action<R: Read>(cmd: CliCmd, stdin: &mut R) -> Result<PreparedAction, TargetError> {
    match cmd {
        CliCmd::Instances => unreachable!("instances is handled before prepare_action"),
        CliCmd::Status => Ok(PreparedAction::Status),
        CliCmd::Tools => Ok(PreparedAction::Tools),
        CliCmd::Call { tool, args } => {
            let trimmed_tool = tool.trim();
            if trimmed_tool.is_empty() {
                return Err(TargetError::Usage("tool name must not be empty".into()));
            }
            let raw = if args == "-" {
                let mut buf = String::new();
                stdin
                    .read_to_string(&mut buf)
                    .map_err(|err| TargetError::Runtime(format!("failed to read stdin: {err}")))?;
                buf
            } else {
                args
            };
            let arguments = parse_json_object(&raw, "--args")?;
            let wait_ms = arguments.get("wait_ms").and_then(Value::as_u64);
            Ok(PreparedAction::ToolCall {
                name: trimmed_tool.to_string(),
                arguments,
                wait_ms,
            })
        }
        CliCmd::ListSessions => Ok(PreparedAction::ToolCall {
            name: "list_sessions".into(),
            arguments: json!({}),
            wait_ms: None,
        }),
        CliCmd::ListLaunchers => Ok(PreparedAction::ToolCall {
            name: "list_launchers".into(),
            arguments: json!({}),
            wait_ms: None,
        }),
        CliCmd::NewSession {
            name,
            launcher_id,
            cwd,
            command,
        } => {
            let mut map = Map::new();
            if let Some(name) = name {
                map.insert("name".into(), json!(name));
            }
            if let Some(launcher_id) = launcher_id {
                map.insert("launcher_id".into(), json!(launcher_id));
            }
            if let Some(cwd) = cwd {
                map.insert("cwd".into(), json!(cwd));
            }
            if !command.is_empty() {
                map.insert("command".into(), json!(command));
            }
            Ok(PreparedAction::ToolCall {
                name: "new_session".into(),
                arguments: Value::Object(map),
                wait_ms: None,
            })
        }
        CliCmd::ReadSession {
            session,
            scrollback_lines,
        } => {
            let session_id = session.resolve()?;
            let mut map = Map::new();
            map.insert("session_id".into(), json!(session_id));
            if scrollback_lines > 0 {
                map.insert("scrollback_lines".into(), json!(scrollback_lines));
            }
            Ok(PreparedAction::ToolCall {
                name: "read_session".into(),
                arguments: Value::Object(map),
                wait_ms: None,
            })
        }
        CliCmd::SendInput {
            session,
            text,
            stdin: read_stdin,
            keys,
            enter,
            wait_ms,
        } => {
            let session_id = session.resolve()?;
            if text.is_some() && read_stdin {
                return Err(TargetError::Usage(
                    "--text and --stdin cannot be used together".into(),
                ));
            }
            if text.is_none() && !read_stdin && keys.is_empty() && !enter {
                return Err(TargetError::Usage(
                    "send-input requires at least one of --text, --stdin, --key, or --enter".into(),
                ));
            }

            let final_text = if read_stdin {
                let mut buf = String::new();
                stdin
                    .read_to_string(&mut buf)
                    .map_err(|err| TargetError::Runtime(format!("failed to read stdin: {err}")))?;
                if buf.is_empty() && keys.is_empty() && !enter {
                    return Err(TargetError::Usage(
                        "send-input received empty stdin with no --key or --enter".into(),
                    ));
                }
                (!buf.is_empty()).then_some(buf)
            } else {
                if let Some(ref t) = text
                    && t.is_empty()
                    && keys.is_empty()
                    && !enter
                {
                    return Err(TargetError::Usage(
                        "send-input requires non-empty --text, --key, or --enter".into(),
                    ));
                }
                text
            };

            let mut map = Map::new();
            map.insert("session_id".into(), json!(session_id));
            if let Some(t) = final_text {
                map.insert("text".into(), json!(t));
            }
            if !keys.is_empty() {
                map.insert("keys".into(), json!(keys));
            }
            if enter {
                map.insert("enter".into(), json!(true));
            }
            if wait_ms > 0 {
                map.insert("wait_ms".into(), json!(wait_ms));
            }
            Ok(PreparedAction::ToolCall {
                name: "send_input".into(),
                arguments: Value::Object(map),
                wait_ms: (wait_ms > 0).then_some(wait_ms),
            })
        }
        CliCmd::KillSession { session } => {
            let session_id = session.resolve()?;
            Ok(PreparedAction::ToolCall {
                name: "kill_session".into(),
                arguments: json!({ "session_id": session_id }),
                wait_ms: None,
            })
        }
        CliCmd::ListPendingApprovals { session_id } => {
            let mut map = Map::new();
            if let Some(id) = session_id {
                map.insert("session_id".into(), json!(id));
            }
            Ok(PreparedAction::ToolCall {
                name: "list_pending_approvals".into(),
                arguments: Value::Object(map),
                wait_ms: None,
            })
        }
        CliCmd::AnswerApproval {
            pending,
            decision,
            message,
            updated_input,
        } => {
            let pending_id = pending.resolve()?;
            let updated_val = match updated_input {
                Some(raw) => Some(parse_json_object(&raw, "--updated-input")?),
                None => None,
            };
            let mut map = Map::new();
            map.insert("pending_id".into(), json!(pending_id));
            map.insert("decision".into(), json!(decision.as_str()));
            if let Some(msg) = message {
                map.insert("message".into(), json!(msg));
            }
            if let Some(updated) = updated_val {
                map.insert("updated_input".into(), updated);
            }
            Ok(PreparedAction::ToolCall {
                name: "answer_approval".into(),
                arguments: Value::Object(map),
                wait_ms: None,
            })
        }
    }
}

fn render_instances<W: Write>(
    live: &[InstanceRecord],
    current_server_id: Option<&str>,
    json_mode: bool,
    stdout: &mut W,
) {
    let current_id = current_server_id.map(str::trim).filter(|s| !s.is_empty());
    if json_mode {
        let summaries: Vec<SafeInstanceSummary<'_>> = live
            .iter()
            .map(|r| SafeInstanceSummary {
                instance_id: &r.instance_id,
                pid: r.pid,
                kind: r.kind,
                url: &r.url,
                listen: &r.listen,
                port: r.port,
                name: &r.name,
                updated_at: r.updated_at,
                current: current_id.is_some_and(|sid| r.instance_id.eq_ignore_ascii_case(sid)),
            })
            .collect();
        let payload = json!({ "instances": summaries });
        let rendered =
            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
        write_output(stdout, &rendered);
        return;
    }

    if live.is_empty() {
        write_output(stdout, "No running local Gateterm instances found.");
        return;
    }

    for r in live {
        let is_current = current_id.is_some_and(|sid| r.instance_id.eq_ignore_ascii_case(sid));
        let marker = if is_current { " [current]" } else { "" };
        let _ = writeln!(
            stdout,
            "{}  port={}  name={}  id={}  pid={}  url={}{}",
            r.kind.as_str(),
            r.port,
            r.name,
            short_instance_id(&r.instance_id),
            r.pid,
            r.url,
            marker,
        );
    }
}

#[cfg(windows)]
fn attach_parent_console_if_needed() {
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
        STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    fn has_attached_handle(std_handle: u32) -> bool {
        // SAFETY: Standard handle query on Win32; null/invalid handles are checked before GetFileType.
        unsafe {
            let handle: HANDLE = GetStdHandle(std_handle);
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return false;
            }
            GetFileType(handle) != FILE_TYPE_UNKNOWN
        }
    }

    if !has_attached_handle(STD_OUTPUT_HANDLE) && !has_attached_handle(STD_ERROR_HANDLE) {
        // SAFETY: Capture any piped stdin handle before AttachConsole(ATTACH_PARENT_PROCESS),
        // which can otherwise overwrite STD_INPUT_HANDLE with the parent console handle.
        unsafe {
            let orig_in = GetStdHandle(STD_INPUT_HANDLE);
            let has_in = has_attached_handle(STD_INPUT_HANDLE);
            if AttachConsole(ATTACH_PARENT_PROCESS) != 0 && has_in {
                let _ = SetStdHandle(STD_INPUT_HANDLE, orig_in);
            }
        }
    }
}

/// Short-circuit entry point for desktop binaries (`gateterm-desktop-web`, `gateterm-desktop-native`).
///
/// Returns `Some(exit_code)` only when `argv[1] == "cli"`; returns `None` immediately otherwise so
/// GUI launch flags (such as macOS `-psn_...`) are never intercepted.
pub fn try_run_from_env() -> Option<i32> {
    if !std::env::args_os().nth(1).is_some_and(|a| a == "cli") {
        return None;
    }

    #[cfg(windows)]
    attach_parent_console_if_needed();

    let exe_stem = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "gateterm".to_string());
    let bin_name = format!("{exe_stem} cli");

    let mut argv = vec![OsString::from(&bin_name)];
    argv.extend(std::env::args_os().skip(2));

    let cmd = CliArgs::command().bin_name(bin_name);
    let parsed = cmd
        .try_get_matches_from(argv)
        .and_then(|matches| CliArgs::from_arg_matches(&matches));

    match parsed {
        Ok(args) => Some(run(args)),
        Err(err) => {
            let code = err.exit_code();
            let _ = err.print();
            Some(code)
        }
    }
}

/// Runs a parsed `CliArgs` against the current process environment and stdio.
pub fn run(args: CliArgs) -> i32 {
    let env = TargetEnv::from_process();
    run_with_io(
        args,
        &env,
        None,
        std::io::stdin().lock(),
        std::io::stdout().lock(),
        std::io::stderr().lock(),
    )
}

/// Injectable CLI runner used by unit tests and `run()`.
pub fn run_with_io<R: Read, W1: Write, W2: Write>(
    args: CliArgs,
    env: &TargetEnv,
    instances_dir: Option<&Path>,
    mut stdin: R,
    mut stdout: W1,
    mut stderr: W2,
) -> i32 {
    let live_instances = || match instances_dir {
        Some(dir) => discover_live_instances_in(dir),
        None => discover_live_instances(),
    };

    if matches!(args.cmd, CliCmd::Instances) {
        let live = live_instances();
        render_instances(&live, env.server_id.as_deref(), args.json, &mut stdout);
        return 0;
    }

    // Reject conflicting global target selectors before reading stdin or touching disk/network.
    if args.url.is_some() && (args.port.is_some() || args.instance.is_some()) {
        let _ = writeln!(stderr, "error: --url cannot be combined with --port or --instance");
        return 2;
    }

    // Validate command-specific arguments before touching discovery, config, or network.
    let action = match prepare_action(args.cmd, &mut stdin) {
        Ok(action) => action,
        Err(TargetError::Usage(msg)) => {
            let _ = writeln!(stderr, "error: {msg}");
            return 2;
        }
        Err(TargetError::Runtime(msg)) => {
            let _ = writeln!(stderr, "error: {msg}");
            return 1;
        }
    };

    // Load config cleanly: explicit --config errors fail with exit 1; unreadable default config
    // falls back to None so broken default config.toml never blocks explicit --url or auto-discovery.
    let config = match args.config.as_ref() {
        Some(path) => match Config::load(Some(path.clone())) {
            Ok(cfg) => Some(cfg),
            Err(err) => {
                let _ = writeln!(
                    stderr,
                    "error: failed to load config {}: {err:#}",
                    path.display()
                );
                return 1;
            }
        },
        None => Config::load(None).ok(),
    };

    let live = live_instances();
    let inputs = TargetInputs {
        url: args.url,
        token: args.token,
        port: args.port,
        instance: args.instance,
        config_path: args.config,
    };
    let target = match resolve_target(&inputs, env, &live, config.as_ref()) {
        Ok(t) => t,
        Err(TargetError::Usage(msg)) => {
            let _ = writeln!(stderr, "error: {msg}");
            return 2;
        }
        Err(TargetError::Runtime(msg)) => {
            let _ = writeln!(stderr, "error: {msg}");
            return 1;
        }
    };

    let base_url = target.base_url.clone();
    let client = match McpHttpClient::new(target, args.timeout) {
        Ok(c) => c,
        Err(err) => {
            let _ = writeln!(stderr, "error: failed to initialize HTTP client: {err:#}");
            return 1;
        }
    };

    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            let _ = writeln!(stderr, "error: failed to start async runtime: {err}");
            return 1;
        }
    };

    let json_mode = args.json;
    rt.block_on(async move {
        match action {
            PreparedAction::Status => match client.status().await {
                Ok(val) => {
                    let rendered = if json_mode {
                        serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
                    } else {
                        format_status_text(&base_url, &val)
                    };
                    write_output(&mut stdout, &rendered);
                    0
                }
                Err(err) => {
                    let _ = writeln!(stderr, "error: {err}");
                    1
                }
            },
            PreparedAction::Tools => match client.list_tools().await {
                Ok(val) => {
                    let rendered = if json_mode {
                        serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
                    } else {
                        format_tools_text(&val)
                    };
                    write_output(&mut stdout, &rendered);
                    0
                }
                Err(err) => {
                    let _ = writeln!(stderr, "error: {err}");
                    1
                }
            },
            PreparedAction::ToolCall {
                name,
                arguments,
                wait_ms,
            } => match client.call_tool(&name, arguments, wait_ms).await {
                Ok(output) => {
                    let (rendered, is_err) = render_tool_output(&output, json_mode);
                    if is_err {
                        write_output(&mut stderr, &rendered);
                        1
                    } else {
                        write_output(&mut stdout, &rendered);
                        0
                    }
                }
                Err(err) => {
                    let _ = writeln!(stderr, "error: {err}");
                    1
                }
            },
        }
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use clap::Parser;

    use super::*;
    use crate::mcp::cli::target::TargetEnv;
    use crate::mcp::discovery::{InstanceKind, InstanceRegistration};

    #[test]
    fn clap_accepts_global_flags_before_and_after_subcommand_and_all_aliases() {
        let before = CliArgs::try_parse_from([
            "gateterm cli",
            "--url",
            "http://127.0.0.1:7683",
            "list_sessions",
        ])
        .unwrap();
        assert_eq!(before.url.as_deref(), Some("http://127.0.0.1:7683"));
        assert!(matches!(before.cmd, CliCmd::ListSessions));

        let after = CliArgs::try_parse_from([
            "gateterm cli",
            "ls",
            "--url",
            "http://127.0.0.1:7683",
            "--json",
        ])
        .unwrap();
        assert_eq!(after.url.as_deref(), Some("http://127.0.0.1:7683"));
        assert!(after.json);
        assert!(matches!(after.cmd, CliCmd::ListSessions));

        // Verify all meta subcommands and aliases parse.
        assert!(matches!(
            CliArgs::try_parse_from(["gateterm cli", "instances"])
                .unwrap()
                .cmd,
            CliCmd::Instances
        ));
        assert!(matches!(
            CliArgs::try_parse_from(["gateterm cli", "ls-instances"])
                .unwrap()
                .cmd,
            CliCmd::Instances
        ));
        assert!(matches!(
            CliArgs::try_parse_from(["gateterm cli", "status"])
                .unwrap()
                .cmd,
            CliCmd::Status
        ));
        assert!(matches!(
            CliArgs::try_parse_from(["gateterm cli", "tools"])
                .unwrap()
                .cmd,
            CliCmd::Tools
        ));
        assert!(matches!(
            CliArgs::try_parse_from(["gateterm cli", "call", "list_sessions"])
                .unwrap()
                .cmd,
            CliCmd::Call { .. }
        ));

        // Verify all 8 MCP tool subcommands with kebab-case, snake_case, and short aliases.
        for alias in ["list-sessions", "list_sessions", "ls"] {
            assert!(matches!(
                CliArgs::try_parse_from(["gateterm cli", alias])
                    .unwrap()
                    .cmd,
                CliCmd::ListSessions
            ));
        }
        for alias in ["list-launchers", "list_launchers"] {
            assert!(matches!(
                CliArgs::try_parse_from(["gateterm cli", alias])
                    .unwrap()
                    .cmd,
                CliCmd::ListLaunchers
            ));
        }
        for alias in ["new-session", "new_session"] {
            let parsed = CliArgs::try_parse_from([
                "gateterm cli",
                alias,
                "--name",
                "demo",
                "--cwd",
                "/tmp",
                "--",
                "sh",
                "-c",
                "echo hi",
            ])
            .unwrap();
            match parsed.cmd {
                CliCmd::NewSession {
                    name,
                    cwd,
                    command,
                    ..
                } => {
                    assert_eq!(name.as_deref(), Some("demo"));
                    assert_eq!(cwd.as_deref(), Some("/tmp"));
                    assert_eq!(command, vec!["sh", "-c", "echo hi"]);
                }
                other => panic!("expected NewSession for {alias}, got {other:?}"),
            }
        }
        for alias in ["read-session", "read_session", "read"] {
            assert!(matches!(
                CliArgs::try_parse_from(["gateterm cli", alias, "1", "--scrollback", "50"])
                    .unwrap()
                    .cmd,
                CliCmd::ReadSession {
                    scrollback_lines: 50,
                    ..
                }
            ));
        }
        for alias in ["send-input", "send_input", "send"] {
            let parsed = CliArgs::try_parse_from([
                "gateterm cli",
                alias,
                "1",
                "--text",
                "hi",
                "--key",
                "Ctrl+C",
                "--key",
                "Enter",
                "--enter",
                "--wait",
                "2500",
            ])
            .unwrap();
            match parsed.cmd {
                CliCmd::SendInput {
                    session,
                    text,
                    stdin,
                    keys,
                    enter,
                    wait_ms,
                } => {
                    assert_eq!(session.positional, Some(1));
                    assert_eq!(session.flag, None);
                    assert_eq!(text.as_deref(), Some("hi"));
                    assert!(!stdin);
                    assert_eq!(keys, vec!["Ctrl+C", "Enter"]);
                    assert!(enter);
                    assert_eq!(wait_ms, 2500);
                }
                other => panic!("expected SendInput for {alias}, got {other:?}"),
            }
        }
        let send_stdin = CliArgs::try_parse_from([
            "gateterm cli",
            "send-input",
            "--session-id",
            "1",
            "--stdin",
        ])
        .unwrap();
        match send_stdin.cmd {
            CliCmd::SendInput { session, stdin, .. } => {
                assert_eq!(session.positional, None);
                assert_eq!(session.flag, Some(1));
                assert!(stdin);
            }
            other => panic!("expected SendInput, got {other:?}"),
        }
        for alias in ["kill-session", "kill_session", "kill"] {
            assert!(matches!(
                CliArgs::try_parse_from(["gateterm cli", alias, "1"])
                    .unwrap()
                    .cmd,
                CliCmd::KillSession { .. }
            ));
        }
        for alias in ["list-pending-approvals", "list_pending_approvals", "pending"] {
            assert!(matches!(
                CliArgs::try_parse_from(["gateterm cli", alias, "--session-id", "3"])
                    .unwrap()
                    .cmd,
                CliCmd::ListPendingApprovals {
                    session_id: Some(3)
                }
            ));
        }
        for alias in ["answer-approval", "answer_approval", "answer"] {
            assert!(matches!(
                CliArgs::try_parse_from([
                    "gateterm cli",
                    alias,
                    "p1",
                    "--decision",
                    "allow",
                    "--message",
                    "ok",
                ])
                .unwrap()
                .cmd,
                CliCmd::AnswerApproval { .. }
            ));
        }
    }

    #[test]
    fn rejects_malformed_llm_arguments_with_exit_code_2() {
        let tmp = tempfile::tempdir().unwrap();
        let cases: &[&[&str]] = &[
            &["gateterm cli", "read-session", "1", "--session-id", "1"],
            &["gateterm cli", "read-session"],
            &["gateterm cli", "send-input", "1"],
            &["gateterm cli", "send-input", "1", "--text", "a", "--stdin"],
            &[
                "gateterm cli",
                "answer-approval",
                "p1",
                "--pending-id",
                "p1",
                "--decision",
                "allow",
            ],
            &["gateterm cli", "answer-approval", "--decision", "allow"],
            &[
                "gateterm cli",
                "answer-approval",
                "p1",
                "--decision",
                "allow",
                "--updated-input",
                r#"["not","an","object"]"#,
            ],
            &[
                "gateterm cli",
                "call",
                "list_sessions",
                "--args",
                r#"["not","object"]"#,
            ],
        ];

        for argv in cases {
            let args = CliArgs::try_parse_from(*argv).unwrap_or_else(|e| {
                panic!("expected clap parse ok before validation for {argv:?}: {e}")
            });
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let code = run_with_io(
                args,
                &TargetEnv::default(),
                Some(tmp.path()),
                Cursor::new(Vec::<u8>::new()),
                &mut stdout,
                &mut stderr,
            );
            assert_eq!(
                code,
                2,
                "expected exit code 2 for {argv:?}, got {code}; stdout={}, stderr={}",
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr)
            );
            assert!(
                stdout.is_empty(),
                "expected empty stdout on usage error for {argv:?}"
            );
            assert!(
                !stderr.is_empty(),
                "expected diagnostic message on stderr for {argv:?}"
            );
        }
    }

    #[test]
    fn instances_subcommand_never_outputs_tokens_and_marks_current_server() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("instances");
        let reg = InstanceRegistration::register_in(
            dir.clone(),
            InstanceKind::Server,
            "11112222333344445555666677778888".into(),
            "127.0.0.1:17683".parse().unwrap(),
            "super-secret-token".into(),
            "my-local-box".into(),
        )
        .unwrap();

        let env = TargetEnv {
            url: None,
            token: None,
            server_id: Some("11112222333344445555666677778888".into()),
        };

        // Text mode
        let text_args = CliArgs::try_parse_from(["gateterm cli", "instances"]).unwrap();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_with_io(
            text_args,
            &env,
            Some(&dir),
            Cursor::new(Vec::<u8>::new()),
            &mut stdout,
            &mut stderr,
        );
        assert_eq!(code, 0);
        let out_str = String::from_utf8(stdout).unwrap();
        let err_str = String::from_utf8(stderr).unwrap();
        assert!(err_str.is_empty(), "unexpected stderr: {err_str}");
        assert!(
            out_str.contains("[current]"),
            "text output missing [current]: {out_str}"
        );
        assert!(
            out_str.contains("my-local-box"),
            "text output missing node name: {out_str}"
        );
        assert!(
            !out_str.contains("super-secret-token"),
            "text output leaked token: {out_str}"
        );
        assert!(
            !err_str.contains("super-secret-token"),
            "stderr leaked token: {err_str}"
        );

        // JSON mode
        let json_args = CliArgs::try_parse_from(["gateterm cli", "instances", "--json"]).unwrap();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_with_io(
            json_args,
            &env,
            Some(&dir),
            Cursor::new(Vec::<u8>::new()),
            &mut stdout,
            &mut stderr,
        );
        assert_eq!(code, 0);
        let out_str = String::from_utf8(stdout).unwrap();
        let err_str = String::from_utf8(stderr).unwrap();
        assert!(err_str.is_empty(), "unexpected stderr: {err_str}");
        assert!(
            !out_str.contains("super-secret-token"),
            "json output leaked token: {out_str}"
        );
        assert!(
            !err_str.contains("super-secret-token"),
            "stderr leaked token: {err_str}"
        );
        let parsed: serde_json::Value = serde_json::from_str(&out_str).unwrap();
        let instances = parsed["instances"].as_array().unwrap();
        assert_eq!(instances.len(), 1);
        assert_eq!(
            instances[0]["instance_id"],
            "11112222333344445555666677778888"
        );
        assert_eq!(instances[0]["current"], true);
        assert!(instances[0].get("token").is_none());

        drop(reg);
    }

    #[test]
    fn explicit_missing_config_fails_with_exit_1() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("does-not-exist.toml");
        let args = CliArgs::try_parse_from([
            "gateterm cli",
            "--config",
            missing.to_str().unwrap(),
            "status",
        ])
        .unwrap();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_with_io(
            args,
            &TargetEnv::default(),
            Some(tmp.path()),
            Cursor::new(Vec::<u8>::new()),
            &mut stdout,
            &mut stderr,
        );
        assert_eq!(code, 1);
        assert!(stdout.is_empty());
        assert!(!stderr.is_empty());
    }

    #[test]
    fn apply_top_level_fallbacks_fills_only_unset_cli_fields() {
        let mut args =
            CliArgs::try_parse_from(["gateterm cli", "--port", "9999", "status"]).unwrap();
        args.apply_top_level_fallbacks(
            Some(PathBuf::from("/tmp/cfg.toml")),
            Some(7683),
            Some("top-tok".into()),
        );
        assert_eq!(args.config, Some(PathBuf::from("/tmp/cfg.toml")));
        assert_eq!(args.port, Some(9999));
        assert_eq!(args.token.as_deref(), Some("top-tok"));
    }

    #[test]
    fn call_args_from_stdin_rejects_non_object_with_exit_code_2() {
        let tmp = tempfile::tempdir().unwrap();
        let args =
            CliArgs::try_parse_from(["gateterm cli", "call", "list_sessions", "--args", "-"])
                .unwrap();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_with_io(
            args,
            &TargetEnv::default(),
            Some(tmp.path()),
            Cursor::new(b"[\"not\",\"an\",\"object\"]".to_vec()),
            &mut stdout,
            &mut stderr,
        );
        assert_eq!(code, 2);
        assert!(stdout.is_empty());
        assert!(String::from_utf8_lossy(&stderr).contains("JSON object"));
    }

    #[test]
    fn standalone_help_uses_custom_bin_name_and_includes_env_help() {
        let cmd = CliArgs::command().bin_name("gateterm-desktop-web cli");
        let err = cmd
            .try_get_matches_from(["gateterm-desktop-web cli", "--help"])
            .unwrap_err();
        assert_eq!(err.exit_code(), 0);
        let rendered = err.to_string();
        assert!(rendered.contains("Usage: gateterm-desktop-web cli"));
        assert!(rendered.contains("GATETERM_URL"));
        assert!(rendered.contains("GATETERM_SERVER_ID"));
        assert!(rendered.contains("<binary> cli status"));
        assert!(rendered.contains("cmd.exe"));
    }
}
