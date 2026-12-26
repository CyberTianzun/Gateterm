use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;

use crate::config::Config;
use crate::mcp::discovery::InstanceRecord;

const DEFAULT_PORT: u16 = 7683;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub base_url: String,
    pub mcp_url: String,
    pub status_url: String,
    pub embedded_token: Option<String>,
    pub is_loopback: bool,
    pub port: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTarget {
    pub base_url: String,
    pub mcp_url: String,
    pub status_url: String,
    pub token: String,
    pub bypass_proxy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetError {
    Usage(String),
    Runtime(String),
}

impl fmt::Display for TargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(msg) | Self::Runtime(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for TargetError {}

#[derive(Debug, Clone, Default)]
pub struct TargetInputs {
    pub url: Option<String>,
    pub token: Option<String>,
    pub port: Option<u16>,
    pub instance: Option<String>,
    pub config_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Default)]
pub struct TargetEnv {
    pub url: Option<String>,
    pub token: Option<String>,
    pub server_id: Option<String>,
}

impl TargetEnv {
    pub fn from_process() -> Self {
        Self {
            url: env_non_empty("GATETERM_URL"),
            token: env_non_empty("GATETERM_TOKEN"),
            server_id: env_non_empty("GATETERM_SERVER_ID"),
        }
    }
}

fn non_empty(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .and_then(|v| non_empty(Some(&v)).map(str::to_string))
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Ok(v4) = host.parse::<Ipv4Addr>() {
        return v4.is_loopback();
    }
    if let Some(inner) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if let Ok(v6) = inner.parse::<Ipv6Addr>() {
            return v6.is_loopback();
        }
    }
    false
}

fn normalize_base_path(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    let stripped = trimmed
        .strip_suffix("/mcp")
        .or_else(|| trimmed.strip_suffix("/ws"))
        .unwrap_or(trimmed);
    stripped.trim_end_matches('/').to_string()
}

pub fn parse_target_url(raw: &str) -> Result<ParsedUrl, TargetError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(TargetError::Usage(
            "target URL must not be empty (e.g. http://127.0.0.1:7683)".into(),
        ));
    }

    let mut url = reqwest::Url::parse(trimmed).map_err(|err| {
        TargetError::Usage(format!(
            "invalid target URL: {err} (expected a full URL, e.g. http://127.0.0.1:7683)"
        ))
    })?;

    match url.scheme() {
        "http" | "https" => {}
        "ws" => {
            url.set_scheme("http")
                .map_err(|_| TargetError::Usage("invalid ws target URL".into()))?;
        }
        "wss" => {
            url.set_scheme("https")
                .map_err(|_| TargetError::Usage("invalid wss target URL".into()))?;
        }
        other => {
            return Err(TargetError::Usage(format!(
                "unsupported URL scheme '{other}' (expected http, https, ws, or wss)"
            )));
        }
    }

    let host = url
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| TargetError::Usage("target URL is missing a host".into()))?;
    let is_loopback = is_loopback_host(host);

    let frag_token = url.fragment().and_then(|frag| {
        let escaped = frag.replace('#', "%23");
        let synthetic = format!("http://dummy.invalid/?{escaped}");
        reqwest::Url::parse(&synthetic).ok().and_then(|u| {
            u.query_pairs()
                .filter(|(k, _)| k == "token")
                .find_map(|(_, v)| non_empty(Some(v.as_ref())).map(str::to_string))
        })
    });
    let query_token = url
        .query_pairs()
        .filter(|(k, _)| k == "token")
        .find_map(|(_, v)| non_empty(Some(v.as_ref())).map(str::to_string));
    let embedded_token = frag_token.or(query_token);

    url.set_fragment(None);
    url.set_query(None);
    let _ = url.set_username("");
    let _ = url.set_password(None);

    let normalized_path = normalize_base_path(url.path());
    url.set_path(&normalized_path);

    let base_url = url.as_str().trim_end_matches('/').to_string();
    let mcp_url = format!("{base_url}/mcp");
    let status_url = format!("{base_url}/api/mcp/status");
    let port = url.port_or_known_default();

    Ok(ParsedUrl {
        base_url,
        mcp_url,
        status_url,
        embedded_token,
        is_loopback,
        port,
    })
}

fn short_instance_id(id: &str) -> &str {
    match id.char_indices().nth(8) {
        Some((idx, _)) => &id[..idx],
        None => id,
    }
}

fn format_candidates(instances: &[&InstanceRecord]) -> String {
    let mut out = String::new();
    for inst in instances {
        out.push_str(&format!(
            "\n  - port={} name={} kind={} id={} pid={}",
            inst.port,
            inst.name,
            inst.kind.as_str(),
            short_instance_id(&inst.instance_id),
            inst.pid,
        ));
    }
    out
}

fn local_loopback_target(port: u16, token: &str) -> ResolvedTarget {
    let base_url = format!("http://127.0.0.1:{port}");
    ResolvedTarget {
        mcp_url: format!("{base_url}/mcp"),
        status_url: format!("{base_url}/api/mcp/status"),
        base_url,
        token: token.to_string(),
        bypass_proxy: true,
    }
}

fn resolve_from_url(
    raw_url: &str,
    cli_token: Option<&str>,
    env_token: Option<&str>,
    live_instances: &[InstanceRecord],
) -> Result<ResolvedTarget, TargetError> {
    let parsed = parse_target_url(raw_url)?;
    let token = cli_token
        .map(str::to_string)
        .or_else(|| parsed.embedded_token.clone())
        .or_else(|| env_token.map(str::to_string))
        .or_else(|| {
            if parsed.is_loopback {
                parsed.port.and_then(|port| {
                    let mut matches = live_instances
                        .iter()
                        .filter(|inst| inst.port == port)
                        .filter_map(|inst| non_empty(Some(&inst.token)));
                    let first = matches.next()?;
                    if matches.next().is_some() {
                        None
                    } else {
                        Some(first.to_string())
                    }
                })
            } else {
                None
            }
        });

    let Some(token) = token else {
        return Err(TargetError::Runtime(format!(
            "no authentication token available for {}; pass --token, set GATETERM_TOKEN, or include #token=<token> in the URL",
            parsed.base_url
        )));
    };

    Ok(ResolvedTarget {
        base_url: parsed.base_url,
        mcp_url: parsed.mcp_url,
        status_url: parsed.status_url,
        token,
        bypass_proxy: parsed.is_loopback,
    })
}

fn resolve_from_instance(
    record: &InstanceRecord,
    cli_token: Option<&str>,
) -> Result<ResolvedTarget, TargetError> {
    let parsed = parse_target_url(&record.url).unwrap_or_else(|_| {
        let base_url = format!("http://127.0.0.1:{}", record.port);
        ParsedUrl {
            mcp_url: format!("{base_url}/mcp"),
            status_url: format!("{base_url}/api/mcp/status"),
            base_url,
            embedded_token: None,
            is_loopback: true,
            port: Some(record.port),
        }
    });

    let token = cli_token
        .or_else(|| non_empty(Some(&record.token)))
        .ok_or_else(|| {
            TargetError::Runtime(format!(
                "discovered gateterm instance {} (port {}) has no token; pass --token",
                short_instance_id(&record.instance_id),
                record.port
            ))
        })?;

    Ok(ResolvedTarget {
        base_url: parsed.base_url,
        mcp_url: parsed.mcp_url,
        status_url: parsed.status_url,
        token: token.to_string(),
        // Locally discovered instances always run on this machine (even when bound to a
        // specific LAN IP); never route local Bearer tokens through the system HTTP proxy.
        bypass_proxy: true,
    })
}

fn match_by_instance_selector<'a>(
    candidates: &[&'a InstanceRecord],
    selector: &str,
) -> Vec<&'a InstanceRecord> {
    let exact_id: Vec<_> = candidates
        .iter()
        .copied()
        .filter(|r| r.instance_id.eq_ignore_ascii_case(selector))
        .collect();
    if !exact_id.is_empty() {
        return exact_id;
    }

    let selector_lower = selector.to_ascii_lowercase();
    let prefix_id: Vec<_> = candidates
        .iter()
        .copied()
        .filter(|r| r.instance_id.to_ascii_lowercase().starts_with(&selector_lower))
        .collect();
    if !prefix_id.is_empty() {
        return prefix_id;
    }

    candidates
        .iter()
        .copied()
        .filter(|r| r.name.eq_ignore_ascii_case(selector))
        .collect()
}

pub fn resolve_target(
    inputs: &TargetInputs,
    env: &TargetEnv,
    live_instances: &[InstanceRecord],
    config: Option<&Config>,
) -> Result<ResolvedTarget, TargetError> {
    let cli_token = non_empty(inputs.token.as_deref());
    let cli_port = inputs.port;

    let env_url = non_empty(env.url.as_deref());
    let env_token = non_empty(env.token.as_deref());
    let env_server_id = non_empty(env.server_id.as_deref());
    let config_token = config.and_then(|c| non_empty(c.token.as_deref()));

    // Step 1: Explicit CLI --url (mutually exclusive with --port / --instance).
    if let Some(raw_url) = inputs.url.as_deref() {
        if cli_port.is_some() || inputs.instance.is_some() {
            return Err(TargetError::Usage(
                "--url cannot be combined with --port or --instance".into(),
            ));
        }
        return resolve_from_url(raw_url, cli_token, env_token, live_instances);
    }

    let cli_instance = match inputs.instance.as_deref() {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(TargetError::Usage("--instance must not be empty".into()));
            }
            Some(trimmed)
        }
        None => None,
    };

    // Step 2: Explicit CLI --instance and/or --port (overrides GATETERM_URL).
    if cli_instance.is_some() || cli_port.is_some() {
        let port_filtered: Vec<&InstanceRecord> = live_instances
            .iter()
            .filter(|r| cli_port.is_none_or(|p| r.port == p))
            .collect();

        let matches = match cli_instance {
            Some(selector) => match_by_instance_selector(&port_filtered, selector),
            None => port_filtered,
        };

        match matches.as_slice() {
            [only] => return resolve_from_instance(only, cli_token),
            many if many.len() > 1 => {
                return Err(TargetError::Runtime(format!(
                    "multiple local gateterm instances matched; narrow with --port or full --instance id:{}",
                    format_candidates(many)
                )));
            }
            _ => {
                if cli_instance.is_none() {
                    if let Some(port) = cli_port {
                        if let Some(token) = cli_token.or(env_token).or(config_token) {
                            return Ok(local_loopback_target(port, token));
                        }
                        let mut msg = format!(
                            "no live local gateterm instance found on port {port} and no token is available; pass --token, set GATETERM_TOKEN, or configure token in config.toml"
                        );
                        if !live_instances.is_empty() {
                            let all: Vec<&InstanceRecord> = live_instances.iter().collect();
                            msg.push_str("; running instances:");
                            msg.push_str(&format_candidates(&all));
                        }
                        return Err(TargetError::Runtime(msg));
                    }
                }
                let mut msg = String::from("no live local gateterm instance matched the requested selector");
                if !live_instances.is_empty() {
                    let all: Vec<&InstanceRecord> = live_instances.iter().collect();
                    msg.push_str("; running instances:");
                    msg.push_str(&format_candidates(&all));
                }
                return Err(TargetError::Runtime(msg));
            }
        }
    }

    // Step 3: Env GATETERM_URL.
    if let Some(raw_url) = env_url {
        return resolve_from_url(raw_url, cli_token, env_token, live_instances);
    }

    // Step 4: Zero-arg local auto-discovery.
    // 4a: GATETERM_SERVER_ID matches a live instance's instance_id.
    if let Some(server_id) = env_server_id {
        if let Some(matched) = live_instances
            .iter()
            .find(|r| r.instance_id.eq_ignore_ascii_case(server_id))
        {
            return resolve_from_instance(matched, cli_token);
        }
    }

    // 4b: Exactly 1 live instance.
    if let [only] = live_instances {
        return resolve_from_instance(only, cli_token);
    }

    // 4c: >= 2 live instances -> refuse with candidate list (never printing tokens).
    if live_instances.len() >= 2 {
        let all: Vec<&InstanceRecord> = live_instances.iter().collect();
        return Err(TargetError::Runtime(format!(
            "multiple local gateterm instances are running; specify --port, --instance, or --url:{}",
            format_candidates(&all)
        )));
    }

    // 4d: 0 live instances -> config fallback.
    if let Some(token) = cli_token.or(env_token).or(config_token) {
        let port = config
            .and_then(|c| c.listen)
            .map(|addr| addr.port())
            .unwrap_or(DEFAULT_PORT);
        return Ok(local_loopback_target(port, token));
    }

    Err(TargetError::Runtime(
        "no running local gateterm instance found and no authentication token is configured; start gateterm-server or gateterm-desktop, or pass --url and --token"
            .into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::discovery::{InstanceKind, DISCOVERY_VERSION};

    fn mk_instance(
        instance_id: &str,
        port: u16,
        kind: InstanceKind,
        name: &str,
        token: &str,
        pid: u32,
    ) -> InstanceRecord {
        InstanceRecord {
            version: DISCOVERY_VERSION,
            instance_id: instance_id.to_string(),
            pid,
            pid_started_at: 1000,
            kind,
            url: format!("http://127.0.0.1:{port}"),
            listen: format!("127.0.0.1:{port}"),
            port,
            token: token.to_string(),
            name: name.to_string(),
            updated_at: 2000,
        }
    }

    #[test]
    fn parse_target_url_extracts_fragment_and_query_tokens_and_strips_credentials() {
        let parsed =
            parse_target_url("http://192.168.1.10:7683/#token=a%2Bb+c&title=Mac").unwrap();
        assert_eq!(parsed.base_url, "http://192.168.1.10:7683");
        assert_eq!(parsed.mcp_url, "http://192.168.1.10:7683/mcp");
        assert_eq!(parsed.status_url, "http://192.168.1.10:7683/api/mcp/status");
        assert_eq!(parsed.embedded_token.as_deref(), Some("a+b c"));
        assert!(!parsed.is_loopback);
        assert_eq!(parsed.port, Some(7683));

        let query_parsed =
            parse_target_url("https://term.example.com/?token=tok%3D1").unwrap();
        assert_eq!(query_parsed.embedded_token.as_deref(), Some("tok=1"));
        assert_eq!(query_parsed.base_url, "https://term.example.com");
        assert_eq!(query_parsed.mcp_url, "https://term.example.com/mcp");
        assert_eq!(
            query_parsed.status_url,
            "https://term.example.com/api/mcp/status"
        );
        assert!(!query_parsed.is_loopback);

        // Fragment token wins over query token when both present.
        let both = parse_target_url(
            "https://term.example.com/?token=query-tok#token=frag-tok",
        )
        .unwrap();
        assert_eq!(both.embedded_token.as_deref(), Some("frag-tok"));
        assert_eq!(both.base_url, "https://term.example.com");

        // Blank fragment token yields None.
        let blank_frag =
            parse_target_url("https://term.example.com/#token=%20%20").unwrap();
        assert_eq!(blank_frag.embedded_token, None);

        // Unencoded '#' inside fragment does not truncate subsequent '#token=...' or token value.
        let hash_before =
            parse_target_url("http://127.0.0.1:7683/#title=foo#bar&token=after-hash").unwrap();
        assert_eq!(hash_before.embedded_token.as_deref(), Some("after-hash"));
        let hash_in_tok =
            parse_target_url("http://127.0.0.1:7683/#token=a#b&title=Mac").unwrap();
        assert_eq!(hash_in_tok.embedded_token.as_deref(), Some("a#b"));

        // Empty, missing-scheme, and unsupported-scheme URLs rejected with TargetError::Usage
        // and include a concrete example without echoing raw input.
        match parse_target_url("   ").unwrap_err() {
            TargetError::Usage(msg) => {
                assert!(msg.contains("http://127.0.0.1:7683"), "missing example: {msg}");
            }
            other => panic!("expected Usage error, got {other:?}"),
        }
        match parse_target_url("127.0.0.1:7683/#token=raw-secret").unwrap_err() {
            TargetError::Usage(msg) => {
                assert!(msg.contains("http://127.0.0.1:7683"), "missing example: {msg}");
                assert!(!msg.contains("raw-secret"), "leaked raw URL secret: {msg}");
            }
            other => panic!("expected Usage error, got {other:?}"),
        }
        assert!(matches!(
            parse_target_url("ftp://host:7683"),
            Err(TargetError::Usage(_))
        ));
    }

    #[test]
    fn parse_target_url_normalizes_subpaths_mcp_and_ws_schemes() {
        let subpath =
            parse_target_url("https://proxy.example.com/gateterm/mcp/").unwrap();
        assert_eq!(subpath.base_url, "https://proxy.example.com/gateterm");
        assert_eq!(subpath.mcp_url, "https://proxy.example.com/gateterm/mcp");
        assert_eq!(
            subpath.status_url,
            "https://proxy.example.com/gateterm/api/mcp/status"
        );
        assert!(!subpath.is_loopback);

        let wss = parse_target_url("wss://proxy.example.com/gateterm/ws").unwrap();
        assert_eq!(wss.base_url, "https://proxy.example.com/gateterm");
        assert_eq!(wss.mcp_url, "https://proxy.example.com/gateterm/mcp");
        assert_eq!(
            wss.status_url,
            "https://proxy.example.com/gateterm/api/mcp/status"
        );

        let ws_local = parse_target_url("ws://127.0.0.1:7683/ws").unwrap();
        assert_eq!(ws_local.base_url, "http://127.0.0.1:7683");
        assert_eq!(ws_local.mcp_url, "http://127.0.0.1:7683/mcp");
        assert_eq!(ws_local.status_url, "http://127.0.0.1:7683/api/mcp/status");
        assert!(ws_local.is_loopback);
        assert_eq!(ws_local.port, Some(7683));

        let ipv6 = parse_target_url("http://[::1]:17683/mcp").unwrap();
        assert_eq!(ipv6.base_url, "http://[::1]:17683");
        assert_eq!(ipv6.mcp_url, "http://[::1]:17683/mcp");
        assert_eq!(ipv6.status_url, "http://[::1]:17683/api/mcp/status");
        assert!(ipv6.is_loopback);
        assert_eq!(ipv6.port, Some(17683));
    }

    #[test]
    fn resolve_target_enforces_cli_precedence_conflicts_and_token_isolation() {
        let local_inst = mk_instance(
            "aaaa1111bbbb2222cccc3333dddd4444",
            17683,
            InstanceKind::DesktopWeb,
            "desktop-box",
            "local-tok",
            4242,
        );
        let live = vec![local_inst];

        // Explicit --url + --port -> Usage error.
        let err = resolve_target(
            &TargetInputs {
                url: Some("http://127.0.0.1:17683".into()),
                port: Some(17683),
                ..Default::default()
            },
            &TargetEnv::default(),
            &live,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, TargetError::Usage(_)));

        // Explicit --url + --instance -> Usage error.
        let err = resolve_target(
            &TargetInputs {
                url: Some("http://127.0.0.1:17683".into()),
                instance: Some("aaaa1111".into()),
                ..Default::default()
            },
            &TargetEnv::default(),
            &live,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, TargetError::Usage(_)));

        // GATETERM_URL set + explicit --port 17683 -> selects local :17683, ignores GATETERM_URL and GATETERM_TOKEN.
        let resolved = resolve_target(
            &TargetInputs {
                port: Some(17683),
                ..Default::default()
            },
            &TargetEnv {
                url: Some("https://remote.example.com".into()),
                token: Some("remote-tok".into()),
                server_id: None,
            },
            &live,
            None,
        )
        .unwrap();
        assert_eq!(resolved.base_url, "http://127.0.0.1:17683");
        assert_eq!(resolved.token, "local-tok");
        assert!(resolved.bypass_proxy);

        // Explicit --token "override" with --port 17683 -> resolves token == "override".
        let overridden = resolve_target(
            &TargetInputs {
                port: Some(17683),
                token: Some("override".into()),
                ..Default::default()
            },
            &TargetEnv {
                url: Some("https://remote.example.com".into()),
                token: Some("remote-tok".into()),
                server_id: None,
            },
            &live,
            None,
        )
        .unwrap();
        assert_eq!(overridden.base_url, "http://127.0.0.1:17683");
        assert_eq!(overridden.token, "override");

        // Whitespace-only GATETERM_URL and GATETERM_TOKEN treated as unset; falls through to auto-discovery.
        let ws_env = resolve_target(
            &TargetInputs::default(),
            &TargetEnv {
                url: Some("   ".into()),
                token: Some("  ".into()),
                server_id: Some("\t".into()),
            },
            &live,
            None,
        )
        .unwrap();
        assert_eq!(ws_env.base_url, "http://127.0.0.1:17683");
        assert_eq!(ws_env.token, "local-tok");

        // Loopback --url http://127.0.0.1:17683 without token borrows matching live discovered instance's token.
        let loopback_borrowed = resolve_target(
            &TargetInputs {
                url: Some("http://127.0.0.1:17683".into()),
                ..Default::default()
            },
            &TargetEnv::default(),
            &live,
            None,
        )
        .unwrap();
        assert_eq!(loopback_borrowed.base_url, "http://127.0.0.1:17683");
        assert_eq!(loopback_borrowed.token, "local-tok");

        // Remote --url https://remote.example.com without any token fails with Runtime and leaks no token.
        let remote_err = resolve_target(
            &TargetInputs {
                url: Some("https://remote.example.com".into()),
                ..Default::default()
            },
            &TargetEnv::default(),
            &live,
            None,
        )
        .unwrap_err();
        match remote_err {
            TargetError::Runtime(msg) => {
                assert!(!msg.contains("local-tok"));
            }
            other => panic!("expected Runtime error, got {other:?}"),
        }
    }

    #[test]
    fn resolve_target_auto_discovery_self_match_multi_refusal_and_config_fallback() {
        let inst_a = mk_instance(
            "abc11111000000000000000000000001",
            7683,
            InstanceKind::Server,
            "server-a",
            "secret-tok-a",
            1001,
        );
        let inst_b = mk_instance(
            "abc22222000000000000000000000002",
            17683,
            InstanceKind::DesktopNative,
            "desktop-b",
            "secret-tok-b",
            2002,
        );
        let two = vec![inst_a.clone(), inst_b.clone()];

        // 4a: GATETERM_SERVER_ID matches :17683 -> selects :17683 with its discovered token (ignoring GATETERM_TOKEN).
        let self_matched = resolve_target(
            &TargetInputs::default(),
            &TargetEnv {
                url: None,
                token: Some("env-tok-ignored".into()),
                server_id: Some("abc22222000000000000000000000002".into()),
            },
            &two,
            None,
        )
        .unwrap();
        assert_eq!(self_matched.base_url, "http://127.0.0.1:17683");
        assert_eq!(self_matched.token, "secret-tok-b");

        // 4b: One live instance, no flags/env -> selects it with its discovered token (ignoring GATETERM_TOKEN).
        let single = resolve_target(
            &TargetInputs::default(),
            &TargetEnv {
                url: None,
                token: Some("env-tok-ignored".into()),
                server_id: None,
            },
            std::slice::from_ref(&inst_a),
            None,
        )
        .unwrap();
        assert_eq!(single.base_url, "http://127.0.0.1:7683");
        assert_eq!(single.token, "secret-tok-a");

        // 4c: Two live instances, no flags/env/GATETERM_SERVER_ID -> Runtime error listing candidates without tokens.
        let multi_err = resolve_target(
            &TargetInputs::default(),
            &TargetEnv::default(),
            &two,
            None,
        )
        .unwrap_err();
        match multi_err {
            TargetError::Runtime(msg) => {
                assert!(msg.contains("7683"), "missing port 7683: {msg}");
                assert!(msg.contains("17683"), "missing port 17683: {msg}");
                assert!(msg.contains("server-a"), "missing name server-a: {msg}");
                assert!(msg.contains("desktop-b"), "missing name desktop-b: {msg}");
                assert!(msg.contains("gateterm-server"), "missing kind: {msg}");
                assert!(msg.contains("gateterm-desktop-native"), "missing kind: {msg}");
                assert!(msg.contains("abc11111"), "missing short id: {msg}");
                assert!(msg.contains("abc22222"), "missing short id: {msg}");
                assert!(msg.contains("1001"), "missing pid 1001: {msg}");
                assert!(msg.contains("2002"), "missing pid 2002: {msg}");
                assert!(!msg.contains("secret-tok-a"), "leaked token a: {msg}");
                assert!(!msg.contains("secret-tok-b"), "leaked token b: {msg}");
            }
            other => panic!("expected Runtime error, got {other:?}"),
        }

        // Ambiguous --instance prefix matching 2 instances -> Runtime error listing candidates without tokens.
        let ambig_err = resolve_target(
            &TargetInputs {
                instance: Some("abc".into()),
                ..Default::default()
            },
            &TargetEnv::default(),
            &two,
            None,
        )
        .unwrap_err();
        match ambig_err {
            TargetError::Runtime(msg) => {
                assert!(msg.contains("abc11111"));
                assert!(msg.contains("abc22222"));
                assert!(!msg.contains("secret-tok-a"));
                assert!(!msg.contains("secret-tok-b"));
            }
            other => panic!("expected Runtime error, got {other:?}"),
        }

        // 4d: Zero live instances + Config with listen & token -> http://127.0.0.1:8888 with cfg-tok.
        let cfg = Config {
            listen: Some("0.0.0.0:8888".parse().unwrap()),
            token: Some("cfg-tok".into()),
            ..Default::default()
        };
        let fallback = resolve_target(
            &TargetInputs::default(),
            &TargetEnv::default(),
            &[],
            Some(&cfg),
        )
        .unwrap();
        assert_eq!(fallback.base_url, "http://127.0.0.1:8888");
        assert_eq!(fallback.mcp_url, "http://127.0.0.1:8888/mcp");
        assert_eq!(fallback.status_url, "http://127.0.0.1:8888/api/mcp/status");
        assert_eq!(fallback.token, "cfg-tok");
        assert!(fallback.bypass_proxy);

        // 4d: Zero live instances + no token -> Runtime error with startup guidance.
        let no_inst = resolve_target(
            &TargetInputs::default(),
            &TargetEnv::default(),
            &[],
            None,
        )
        .unwrap_err();
        assert!(matches!(no_inst, TargetError::Runtime(_)));
    }

    #[test]
    fn resolve_target_port_fallback_instance_name_and_env_url() {
        let inst_a = mk_instance(
            "abc11111000000000000000000000001",
            7683,
            InstanceKind::Server,
            "Build-Mac",
            "secret-tok-a",
            1001,
        );
        let inst_b = mk_instance(
            "def22222000000000000000000000002",
            17683,
            InstanceKind::DesktopNative,
            "Dev-Win",
            "secret-tok-b",
            2002,
        );
        let two = vec![inst_a, inst_b];

        // --instance matches by exact name (case-insensitive) when not an id prefix.
        let by_name = resolve_target(
            &TargetInputs {
                instance: Some("build-mac".into()),
                ..Default::default()
            },
            &TargetEnv::default(),
            &two,
            None,
        )
        .unwrap();
        assert_eq!(by_name.base_url, "http://127.0.0.1:7683");
        assert_eq!(by_name.token, "secret-tok-a");

        // --instance matches by unique id prefix (case-insensitive).
        let by_prefix = resolve_target(
            &TargetInputs {
                instance: Some("DEF2".into()),
                ..Default::default()
            },
            &TargetEnv::default(),
            &two,
            None,
        )
        .unwrap();
        assert_eq!(by_prefix.base_url, "http://127.0.0.1:17683");
        assert_eq!(by_prefix.token, "secret-tok-b");

        // --port with 0 live matches falls back to http://127.0.0.1:<port> using --token > GATETERM_TOKEN > config.token.
        let cfg = Config {
            token: Some("cfg-tok".into()),
            ..Default::default()
        };
        let port_fallback = resolve_target(
            &TargetInputs {
                port: Some(19999),
                ..Default::default()
            },
            &TargetEnv::default(),
            &two,
            Some(&cfg),
        )
        .unwrap();
        assert_eq!(port_fallback.base_url, "http://127.0.0.1:19999");
        assert_eq!(port_fallback.token, "cfg-tok");
        assert!(port_fallback.bypass_proxy);

        // --port with 0 live matches and no token includes running candidate list without leaking tokens.
        let port_miss_err = resolve_target(
            &TargetInputs {
                port: Some(19999),
                ..Default::default()
            },
            &TargetEnv::default(),
            &two,
            None,
        )
        .unwrap_err();
        match port_miss_err {
            TargetError::Runtime(msg) => {
                assert!(msg.contains("19999"), "missing requested port: {msg}");
                assert!(msg.contains("Build-Mac"), "missing candidate Build-Mac: {msg}");
                assert!(msg.contains("Dev-Win"), "missing candidate Dev-Win: {msg}");
                assert!(!msg.contains("secret-tok-a"), "leaked token a: {msg}");
                assert!(!msg.contains("secret-tok-b"), "leaked token b: {msg}");
            }
            other => panic!("expected Runtime error, got {other:?}"),
        }

        // Step 3: GATETERM_URL with embedded token when no CLI flags are given.
        let env_url = resolve_target(
            &TargetInputs::default(),
            &TargetEnv {
                url: Some("https://remote.example.com/sub/mcp#token=url-tok".into()),
                token: Some("env-tok".into()),
                server_id: None,
            },
            &two,
            None,
        )
        .unwrap();
        assert_eq!(env_url.base_url, "https://remote.example.com/sub");
        assert_eq!(env_url.mcp_url, "https://remote.example.com/sub/mcp");
        assert_eq!(env_url.token, "url-tok");
        assert!(!env_url.bypass_proxy);
    }

    #[test]
    fn discovered_lan_ip_instance_always_bypasses_system_proxy() {
        let mut lan_inst = mk_instance(
            "lan11111000000000000000000000001",
            7683,
            InstanceKind::Server,
            "lan-bound-box",
            "lan-secret-tok",
            3003,
        );
        lan_inst.url = "http://192.168.1.10:7683".to_string();
        lan_inst.listen = "192.168.1.10:7683".to_string();

        let resolved = resolve_target(
            &TargetInputs::default(),
            &TargetEnv::default(),
            &[lan_inst],
            None,
        )
        .unwrap();
        assert_eq!(resolved.base_url, "http://192.168.1.10:7683");
        assert_eq!(resolved.mcp_url, "http://192.168.1.10:7683/mcp");
        assert_eq!(resolved.token, "lan-secret-tok");
        assert!(
            resolved.bypass_proxy,
            "locally discovered LAN-bound instance must bypass system proxy"
        );

        // Explicit remote --url to the same non-loopback IP still respects system proxy.
        let remote = resolve_target(
            &TargetInputs {
                url: Some("http://192.168.1.10:7683/#token=remote-tok".into()),
                ..Default::default()
            },
            &TargetEnv::default(),
            &[],
            None,
        )
        .unwrap();
        assert!(!remote.bypass_proxy);
    }

    #[test]
    fn resolve_target_rejects_blank_cli_url_and_instance_with_usage_error() {
        let live = vec![mk_instance(
            "aaaa1111bbbb2222cccc3333dddd4444",
            7683,
            InstanceKind::Server,
            "local-srv",
            "local-tok",
            1234,
        )];
        let env = TargetEnv {
            url: Some("https://remote.example.com#token=remote-tok".into()),
            token: Some("remote-tok".into()),
            server_id: None,
        };

        // Blank --url must fail with Usage rather than falling through to env or discovery.
        for blank in ["", "   "] {
            let err = resolve_target(
                &TargetInputs {
                    url: Some(blank.into()),
                    ..Default::default()
                },
                &env,
                &live,
                None,
            )
            .unwrap_err();
            assert!(matches!(err, TargetError::Usage(_)), "blank --url {blank:?} got {err:?}");
        }

        // Blank --url combined with --port or --instance triggers conflict Usage error.
        let conflict_port = resolve_target(
            &TargetInputs {
                url: Some("   ".into()),
                port: Some(7683),
                ..Default::default()
            },
            &env,
            &live,
            None,
        )
        .unwrap_err();
        assert!(
            matches!(conflict_port, TargetError::Usage(ref msg) if msg.contains("--url cannot be combined")),
            "expected conflict Usage error, got {conflict_port:?}"
        );

        let conflict_inst = resolve_target(
            &TargetInputs {
                url: Some("http://127.0.0.1:7683".into()),
                instance: Some("   ".into()),
                ..Default::default()
            },
            &env,
            &live,
            None,
        )
        .unwrap_err();
        assert!(
            matches!(conflict_inst, TargetError::Usage(ref msg) if msg.contains("--url cannot be combined")),
            "expected conflict Usage error, got {conflict_inst:?}"
        );

        // Blank --instance must fail with Usage rather than falling through.
        for blank in ["", "   "] {
            let err = resolve_target(
                &TargetInputs {
                    instance: Some(blank.into()),
                    ..Default::default()
                },
                &env,
                &live,
                None,
            )
            .unwrap_err();
            assert!(
                matches!(err, TargetError::Usage(ref msg) if msg.contains("--instance")),
                "blank --instance {blank:?} got {err:?}"
            );
        }
    }
}
