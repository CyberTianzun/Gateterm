//! `gateterm-server hook <url>` —— 给只支持 `type: "command"` 的 agent 用的 hook 客户端。
//!
//! 为什么需要它:Claude Code 多数事件支持 `type: "http"`,可直接 POST 到 server,
//! 但 SessionStart 必须用 command。**Codex 不支持 HTTP** —— 它的 `HookHandlerConfig` 只有 command / prompt / agent
//! 三种(从 codex 二进制里的类型名读出来的),所以必须有一个可执行文件站在中间。
//!
//! 那个可执行文件就是 gateterm 自己。不引入 HTTP 客户端依赖:目标永远是 127.0.0.1,
//! 请求形状完全固定,手写一个几十行的 HTTP/1.1 POST 比拖进一个通用客户端更符合
//! 「单个小体积静态二进制」的定位。
//!
//! 行为约定(顺序就是防线的顺序):
//!
//! 1. 环境里没有 `GATETERM_SESSION_ID` / `GATETERM_HOOK_TOKEN` → **立刻退出,不联网**。
//!    这是「只管托管会话」这条边界的执行点:在 gateterm 之外启动的 agent 拿不到这两个
//!    变量,于是连一个包都不会发出去。
//! 2. 任何失败都**静默 exit 0 且不打印**(若 adapter 要求固定遥测 JSON 如 `{}` 则输出该兜底)
//!    —— 不打印就等于「无决定」,agent 回落到它自己的审批流程。宿主不在、端口换了、
//!    网络抽风,都绝不能把 agent 卡住或者替它决定。
//! 3. **区分阻塞与非阻塞事件**:只有决策类(`is_blocking == true`)才等待最长 590 秒的
//!    人工审批;状态遥测类(`is_blocking == false`)采用毫秒级连接与读取超时,确保服务端
//!    未运行或繁忙时绝不拖慢 agent CLI。

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

/// stdin 的上界,与服务端 `/hook/*` 的 body 上限保持一致。
/// `PostToolUse` 可能带大文件内容或工具输出;超限时丢弃缓冲并继续排空 stdin 后静默退出 0,
/// 避免发出半截 JSON 或提前关闭管道让父进程/PowerShell 包装器触发 broken pipe。
const MAX_STDIN: usize = super::routes::MAX_HOOK_BODY_BYTES;
const MAX_STDIN_DRAIN: usize = super::routes::MAX_HOOK_DRAIN_BYTES;

/// 决策类(阻塞式)hook 那头最长等 600 秒,我们比它短一点收手,好让「无决定」由我们写出来。
const BLOCKING_READ_TIMEOUT: Duration = Duration::from_secs(590);
const BLOCKING_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// 遥测类(非阻塞)hook 只用于状态同步:正常回环耗时 < 1ms,服务端不在线或繁忙时必须
/// 快速 fail-open 返回(< 2s),同时留出足够余量覆盖高负载 Windows/CI 下的回环调度抖动。
const NON_BLOCKING_READ_TIMEOUT: Duration = Duration::from_millis(1200);
const NON_BLOCKING_CONNECT_TIMEOUT: Duration = Duration::from_millis(500);

/// `type: "command"` 类 hook 在目标平台上的命令包装策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandWrap {
    /// 直接 `"<exe>" hook <url>`。
    StandardQuoted,
    /// Windows 下使用 `powershell.exe -EncodedCommand` Base64 脚本包装(兼容 cmd.exe `/C` 和不同 shell)。
    WindowsPowerShellEncoded,
    /// Windows 下使用 `& '<exe>' hook <url>` PowerShell 调用操作符。
    WindowsPowerShellCall,
}

/// 写进 agent 配置里的命令串。包装策略由各 [`super::AgentAdapter::command_wrap`] 决定。
///
/// 二进制路径用 `current_exe()`,跟着安装位置走 —— 换了地方放二进制就得重装,
/// 自检会把它报成 `Outdated`(见 `edit::is_current`)。
pub fn command_for(agent: &str, port: u16, event: &str) -> String {
    let exe = std::env::current_exe()
        .unwrap_or_else(|_| std::path::PathBuf::from("gateterm-server"));
    command_for_executable(agent, port, event, &exe)
}

/// Explicit executable path also lets shell integration tests cover installed paths.
pub fn command_for_executable(agent: &str, port: u16, event: &str, exe: &std::path::Path) -> String {
    let exe = exe.to_string_lossy();
    let url = format!("http://127.0.0.1:{port}/hook/{agent}/{}", super::edit::slug_of_event(event));
    let wrap = super::find(agent)
        .map(|a| a.command_wrap())
        .unwrap_or(CommandWrap::StandardQuoted);
    match (cfg!(windows), wrap) {
        (true, CommandWrap::WindowsPowerShellEncoded) => windows_encoded_command(&exe, &url),
        (true, CommandWrap::WindowsPowerShellCall) => {
            format!("& '{}' hook {url}", exe.replace('\'', "''"))
        }
        (_, CommandWrap::StandardQuoted) | (false, _) => format!("\"{exe}\" hook {url}"),
    }
}

const WINDOWS_COMMAND_PREFIX: &str =
    "powershell.exe -NoLogo -NoProfile -NonInteractive -EncodedCommand ";

fn windows_encoded_command(exe: &str, url: &str) -> String {
    use base64::Engine;
    // agy uses Go's exec.Command("cmd.exe", "/C", command). Quotes inside that
    // single argument become literal \" on Windows. Keep the outer command free
    // of shell punctuation and quote the installed path inside the encoded script.
    // This also works in either shell Claude selects (Git Bash or PowerShell).
    // Let the child inherit stdin directly (RedirectStandardInput = $false) and copy
    // stdout as raw bytes so PowerShell never re-encodes UTF-8 or hits broken pipes.
    // Antigravity requires {} even when telemetry is unavailable.
    let script = format!(
        "$ErrorActionPreference = 'Stop'\n\
         $ProgressPreference = 'SilentlyContinue'\n\
         $url = '{url}'\n\
         if (-not $env:GATETERM_SESSION_ID -or -not $env:GATETERM_HOOK_TOKEN) {{ [Console]::Out.Write('{{}}'); exit 0 }}\n\
         $p = [System.Diagnostics.Process]::new()\n\
         $p.StartInfo.FileName = '{}'\n\
         $p.StartInfo.Arguments = 'hook ' + $url\n\
         $p.StartInfo.UseShellExecute = $false\n\
         $p.StartInfo.RedirectStandardOutput = $true\n\
         $p.StartInfo.CreateNoWindow = $true\n\
         [void]$p.Start()\n\
         $ms = [System.IO.MemoryStream]::new()\n\
         $p.StandardOutput.BaseStream.CopyTo($ms)\n\
         $p.WaitForExit()\n\
         $b = $ms.ToArray()\n\
         if ($b.Length -eq 0) {{ $b = [byte[]]@(123, 125) }}\n\
         $out = [Console]::OpenStandardOutput()\n\
         $out.Write($b, 0, $b.Length)\n\
         $out.Flush()\n\
         exit $p.ExitCode\n",
        exe.replace('\'', "''"),
    );
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    format!("{WINDOWS_COMMAND_PREFIX}{}", base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// Decode only our generated wrapper, for ownership/port/version checks. Never execute it.
pub(crate) fn decode_windows_command(command: &str) -> Option<String> {
    use base64::Engine;
    let encoded = command.strip_prefix(WINDOWS_COMMAND_PREFIX)?;
    if encoded.len() > 32_768 { return None; }
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).ok()?;
    let (chunks, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() { return None; }
    let words: Vec<u16> = chunks.iter().copied().map(u16::from_le_bytes).collect();
    String::from_utf16(&words).ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HookTargetMeta {
    pub is_blocking: bool,
    pub uses_shared_daemon: bool,
    pub telemetry_fallback: Option<Vec<u8>>,
}

pub(crate) fn hook_target_meta(url: &str) -> HookTargetMeta {
    let Some((_, path)) = split_url(url) else {
        return HookTargetMeta {
            is_blocking: false,
            uses_shared_daemon: false,
            telemetry_fallback: None,
        };
    };
    let Some(rest) = path.strip_prefix("/hook/") else {
        return HookTargetMeta {
            is_blocking: false,
            uses_shared_daemon: false,
            telemetry_fallback: None,
        };
    };
    let Some((agent, slug)) = rest.split_once('/') else {
        return HookTargetMeta {
            is_blocking: false,
            uses_shared_daemon: false,
            telemetry_fallback: None,
        };
    };
    let Some(adapter) = super::find(agent) else {
        return HookTargetMeta {
            is_blocking: false,
            uses_shared_daemon: false,
            telemetry_fallback: None,
        };
    };
    let event = super::edit::event_of_slug(slug);
    let is_blocking = adapter.is_blocking(&event);
    let telemetry_fallback = if !is_blocking {
        adapter
            .telemetry_reply()
            .and_then(|v| serde_json::to_vec(&v).ok())
    } else {
        None
    };
    HookTargetMeta {
        is_blocking,
        uses_shared_daemon: adapter.process_watch().is_some(),
        telemetry_fallback,
    }
}

/// 读取至多 `max_bytes` 字节;超出时立刻释放缓冲并在 O(1) 内存下排空剩余流
/// (上限 `max_drain_bytes`),返回 `Ok(None)` 让调用方静默回落而不发半截 JSON。
fn read_stdin_bounded<R: Read>(
    mut reader: R,
    max_bytes: usize,
    max_drain_bytes: usize,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut body = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut overflowed = false;
    let mut drained = 0usize;
    loop {
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            return Ok(if overflowed { None } else { Some(body) });
        }
        if overflowed {
            drained = drained.saturating_add(n);
            if drained >= max_drain_bytes {
                return Ok(None);
            }
            continue;
        }
        if body.len().saturating_add(n) > max_bytes {
            drained = body.len().saturating_add(n);
            body = Vec::new();
            overflowed = true;
            if drained >= max_drain_bytes {
                return Ok(None);
            }
            continue;
        }
        body.extend_from_slice(&chunk[..n]);
    }
}

/// 返回进程退出码。永远是 0 —— 见模块文档第 2 条。
pub fn run(url: &str) -> i32 {
    let debug = std::env::var_os("GATETERM_HOOK_DEBUG").is_some_and(|v| v == "1");
    let meta = hook_target_meta(url);
    let emit_fallback = || {
        if let Some(ref fb) = meta.telemetry_fallback {
            let _ = std::io::stdout().write_all(fb);
            let _ = std::io::stdout().flush();
        }
    };

    let env_session = std::env::var("GATETERM_SESSION_ID")
        .ok()
        .filter(|s| !s.is_empty());
    let env_token = std::env::var("GATETERM_HOOK_TOKEN")
        .ok()
        .filter(|s| !s.is_empty());

    let (session, token, body) = match (env_session, env_token) {
        (Some(session), Some(token)) => {
            match read_stdin_bounded(std::io::stdin(), MAX_STDIN, MAX_STDIN_DRAIN) {
                Ok(Some(body)) => (session, token, body),
                other => {
                    if debug {
                        eprintln!("hook_cli: read_stdin_bounded failed or overflowed: {}", other.is_err());
                    }
                    emit_fallback();
                    return 0;
                }
            }
        }
        (env_session, env_token) => {
            // 共享守护进程可能最先在非 gateterm 终端里被拉起,环境中没有会话 id / 密钥。
            // 仅对声明了 `process_watch` 的守护进程型 agent,在收到真实 payload 且本机已有
            // 落盘 hook-token 时转发给服务端,由服务端按存活终端里的 CLI 进程决定归属或忽略。
            if !meta.uses_shared_daemon {
                emit_fallback();
                return 0;
            }
            let Ok(Some(body)) = read_stdin_bounded(std::io::stdin(), MAX_STDIN, MAX_STDIN_DRAIN)
            else {
                emit_fallback();
                return 0;
            };
            if body.is_empty() {
                emit_fallback();
                return 0;
            }
            let Some(token) = env_token.or_else(|| {
                super::store::default_hook_token_path()
                    .and_then(|p| super::store::read_hook_token(&p).ok().flatten())
            }) else {
                emit_fallback();
                return 0;
            };
            (env_session.unwrap_or_else(|| "0".into()), token, body)
        }
    };

    let (connect_timeout, read_timeout) = if meta.is_blocking {
        (BLOCKING_CONNECT_TIMEOUT, BLOCKING_READ_TIMEOUT)
    } else {
        (NON_BLOCKING_CONNECT_TIMEOUT, NON_BLOCKING_READ_TIMEOUT)
    };

    if debug {
        eprintln!("hook_cli: posting {} bytes to {url} (session={session})", body.len());
    }
    match post_with_timeouts(url, &session, &token, &body, connect_timeout, read_timeout) {
        // 原样透传响应体:决策的方言由服务端的 adapter 渲染,这里不解释它
        Ok(reply) if !reply.is_empty() => {
            let _ = std::io::stdout().write_all(&reply);
            let _ = std::io::stdout().flush();
        }
        other => {
            if debug {
                eprintln!("hook_cli: empty or failed post result: {other:?}");
            }
            emit_fallback();
        }
    }
    0
}

/// `http://127.0.0.1:<port>/<path>` → `(host_port, path)`。只认回环,别的一律不发。
fn split_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("http://127.0.0.1:")?;
    let (port, path) = rest.split_once('/')?;
    port.parse::<u16>().ok()?;
    Some((format!("127.0.0.1:{port}"), format!("/{path}")))
}

/// 解析 hook 目标地址与路径:优先采用环境里合法的非零 `GATETERM_HOOK_PORT`,
/// 同时始终保留回环 URL 校验,绝不放行非回环目标。
pub fn resolve_target(url: &str, env_port: Option<&str>) -> Option<(String, String)> {
    let (fallback_addr, path) = split_url(url)?;
    let addr = env_port
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&p| p > 0)
        .map(|p| format!("127.0.0.1:{p}"))
        .unwrap_or(fallback_addr);
    Some((addr, path))
}

fn post_with_timeouts(
    url: &str,
    session: &str,
    token: &str,
    body: &[u8],
    connect_timeout: Duration,
    read_timeout: Duration,
) -> std::io::Result<Vec<u8>> {
    let env_port = std::env::var("GATETERM_HOOK_PORT").ok();
    let (addr, path) = resolve_target(url, env_port.as_deref())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "bad url"))?;
    let sock = addr
        .parse()
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "bad addr"))?;
    let mut stream = TcpStream::connect_timeout(&sock, connect_timeout)?;
    stream.set_read_timeout(Some(read_timeout))?;

    let head = format!(
        "POST {path} HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Authorization: Bearer {token}\r\n\
         X-Gateterm-Session: {session}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {len}\r\n\
         Connection: close\r\n\r\n",
        len = body.len(),
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    Ok(response_body(&raw))
}

/// 从原始响应里取出 body。
///
/// 只处理我们自己的服务端会产生的形状:`Connection: close` + 明确的
/// `Content-Length`,没有分块编码。**非 2xx 一律当作空 body** —— 那对 agent 就是
/// 「无决定」,而不是把错误页当成决策打出去。
pub fn response_body(raw: &[u8]) -> Vec<u8> {
    let Some(head_end) = find(raw, b"\r\n\r\n") else { return Vec::new() };
    let head = String::from_utf8_lossy(&raw[..head_end]);
    let status_ok = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .is_some_and(|c| (200..300).contains(&c));
    if !status_ok {
        return Vec::new();
    }
    raw[head_end + 4..].to_vec()
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_body_from_a_normal_response() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
        assert_eq!(response_body(raw), b"{}");
    }

    /// 非 2xx 当作无决定,绝不把错误页当决策打给 agent。
    #[test]
    fn non_2xx_yields_no_output() {
        let raw = b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 12\r\n\r\nunauthorized";
        assert!(response_body(raw).is_empty());
    }

    #[test]
    fn truncated_response_yields_no_output() {
        assert!(response_body(b"HTTP/1.1 200 OK").is_empty());
    }

    #[test]
    fn only_loopback_urls_are_accepted() {
        assert!(split_url("http://127.0.0.1:7683/hook/codex/stop").is_some());
        for bad in [
            "https://127.0.0.1:7683/hook/codex/stop",
            "http://10.0.0.1:7683/hook/codex/stop",
            "http://127.0.0.1:notaport/hook/codex/stop",
            "http://127.0.0.1:7683",
        ] {
            assert!(split_url(bad).is_none(), "不该接受: {bad}");
        }
    }

    #[test]
    fn resolve_target_prefers_valid_env_port_and_preserves_loopback_guard() {
        let url = "http://127.0.0.1:7683/hook/codex/stop";
        assert_eq!(
            resolve_target(url, Some("9000")),
            Some(("127.0.0.1:9000".into(), "/hook/codex/stop".into()))
        );
        assert_eq!(
            resolve_target(url, Some(" 9001 ")),
            Some(("127.0.0.1:9001".into(), "/hook/codex/stop".into()))
        );
        for fallback_env in [Some("0"), Some("99999"), Some("abc"), Some(""), Some("   "), None] {
            assert_eq!(
                resolve_target(url, fallback_env),
                Some(("127.0.0.1:7683".into(), "/hook/codex/stop".into())),
                "invalid env_port {fallback_env:?} must fall back to URL port"
            );
        }
        assert_eq!(
            resolve_target("http://10.0.0.1:7683/hook/codex/stop", Some("9000")),
            None
        );
        assert_eq!(
            resolve_target("https://127.0.0.1:7683/hook/codex/stop", Some("9000")),
            None
        );
    }

    #[test]
    fn command_wrap_follows_adapter_strategy_and_defaults_for_unknown_agent() {
        let exe = std::path::Path::new("/bin/gateterm-server");
        let unknown = command_for_executable("future-agent", 7683, "Stop", exe);
        assert_eq!(
            unknown,
            "\"/bin/gateterm-server\" hook http://127.0.0.1:7683/hook/future-agent/stop"
        );
        assert_eq!(CommandWrap::StandardQuoted, CommandWrap::StandardQuoted);
    }

    #[test]
    fn classifies_blocking_and_non_blocking_hook_targets() {
        let claude_perm = hook_target_meta("http://127.0.0.1:7683/hook/claude-code/permission-request");
        assert!(claude_perm.is_blocking);
        assert!(claude_perm.telemetry_fallback.is_none());

        let codex_perm = hook_target_meta("http://127.0.0.1:7683/hook/codex/permission-request");
        assert!(codex_perm.is_blocking);
        assert!(codex_perm.uses_shared_daemon);

        let codex_pre = hook_target_meta("http://127.0.0.1:7683/hook/codex/pre-tool-use");
        assert!(!codex_pre.is_blocking);
        assert!(codex_pre.uses_shared_daemon);

        let claude_stop = hook_target_meta("http://127.0.0.1:7683/hook/claude-code/stop");
        assert!(!claude_stop.is_blocking);
        assert!(claude_stop.telemetry_fallback.is_none());

        let agy_pre = hook_target_meta("http://127.0.0.1:7683/hook/antigravity/pre-invocation");
        assert!(!agy_pre.is_blocking);
        assert_eq!(agy_pre.telemetry_fallback.as_deref(), Some(b"{}".as_slice()));
    }

    #[test]
    fn non_blocking_post_fails_open_quickly_when_server_hangs() {
        // Bind a TCP listener that accepts a connection and never replies, simulating a hung server.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _server = std::thread::spawn(move || {
            if let Ok((_stream, _)) = listener.accept() {
                std::thread::sleep(Duration::from_secs(5));
            }
        });

        let url = format!("http://127.0.0.1:{port}/hook/antigravity/stop");
        let start = std::time::Instant::now();
        let res = post_with_timeouts(
            &url,
            "1",
            "tok",
            b"{}",
            NON_BLOCKING_CONNECT_TIMEOUT,
            NON_BLOCKING_READ_TIMEOUT,
        );
        let elapsed = start.elapsed();
        assert!(res.is_err() || res.unwrap().is_empty());
        assert!(
            elapsed < Duration::from_secs(2),
            "non-blocking hook should fail open in <2s, took {elapsed:?}"
        );
    }

    #[test]
    fn max_stdin_matches_server_hook_body_limit() {
        assert_eq!(MAX_STDIN, super::super::routes::MAX_HOOK_BODY_BYTES);
    }

    #[test]
    fn read_stdin_bounded_buffers_within_limit_and_drains_on_overflow() {
        let within = vec![b'a'; 1024];
        let mut cur = std::io::Cursor::new(within.clone());
        assert_eq!(read_stdin_bounded(&mut cur, 1024, 4096).unwrap(), Some(within));

        let over = vec![b'b'; 20_000];
        let mut cur = std::io::Cursor::new(over);
        assert_eq!(read_stdin_bounded(&mut cur, 1024, 32_768).unwrap(), None);
        assert_eq!(cur.position(), 20_000, "overflowed stdin must be drained to avoid EPIPE");

        // Drain cap prevents unbounded reads from stalled/infinite streams.
        let huge = vec![b'c'; 40_000];
        let mut cur = std::io::Cursor::new(huge);
        assert_eq!(read_stdin_bounded(&mut cur, 1024, 16_384).unwrap(), None);
        assert!(cur.position() >= 16_384 && cur.position() < 40_000);
    }
}
