use std::io;
use std::path::{Component, Path, PathBuf};

use crate::config::FilesConfig;

pub use super::FileError;

fn validate_no_control_chars(s: &str) -> Result<(), FileError> {
    if s.bytes().any(|b| b <= 0x1f || b == 0x7f) {
        return Err(FileError::InvalidPath(
            "path contains control characters".into(),
        ));
    }
    Ok(())
}

fn is_file_uri(s: &str) -> bool {
    s.get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_utf8(input: &str) -> Result<String, FileError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(FileError::InvalidPath(
                    "truncated percent-encoding in file URI".into(),
                ));
            }
            let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) else {
                return Err(FileError::InvalidPath(
                    "invalid percent-encoding in file URI".into(),
                ));
            };
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out)
        .map_err(|_| FileError::InvalidPath("invalid UTF-8 in file URI".into()))?;
    validate_no_control_chars(&decoded)?;
    Ok(decoded)
}

/// 解析 `file://` URI 为本地路径字符串。
///
/// 严格只允许空 host（`file:///...`）或 `file://localhost/...`（忽略大小写），
/// 拒绝任何远程 host 与 UNC 变体（`file:////host/share`、`file:///%5C%5Chost/share` 等）。
pub(crate) fn parse_file_uri_for_os(uri: &str, is_windows: bool) -> Result<String, FileError> {
    validate_no_control_chars(uri)?;
    if !is_file_uri(uri) {
        return Err(FileError::InvalidPath("expected file:// URI".into()));
    }
    let rest = &uri[7..];
    // 先剥离 `#fragment` 与 `?query`，再做 percent-decode，保证路径中编码的 `%23` / `%3F` 被保留。
    let without_frag = rest.split('#').next().unwrap_or(rest);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);
    if without_query.is_empty() {
        return Err(FileError::InvalidPath("empty file:// URI".into()));
    }

    let (authority, path_part) = match without_query.find('/') {
        Some(idx) => (&without_query[..idx], &without_query[idx..]),
        None => (without_query, ""),
    };
    if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
        return Err(FileError::RemoteHostRejected);
    }
    if path_part.is_empty() {
        return Err(FileError::InvalidPath("file:// URI is missing path".into()));
    }

    let decoded = percent_decode_utf8(path_part)?;
    if decoded.starts_with("//")
        || decoded.starts_with(r"/\")
        || decoded.starts_with(r"\\")
        || decoded.starts_with(r"\/")
    {
        return Err(FileError::RemoteHostRejected);
    }

    if is_windows {
        let bytes = decoded.as_bytes();
        if bytes.len() >= 4
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
            && (bytes[3] == b'/' || bytes[3] == b'\\')
        {
            return Ok(decoded[1..].replace('/', "\\"));
        }
        return Err(FileError::InvalidPath(
            "Windows file:// URI must include a drive prefix".into(),
        ));
    }

    Ok(decoded)
}

pub(crate) fn expand_tilde_with_home(raw: &str, home: &Path) -> Result<PathBuf, FileError> {
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        let trimmed = rest.trim_start_matches(['/', '\\']);
        let rel = Path::new(trimmed);
        if matches!(
            rel.components().next(),
            Some(Component::Prefix(_) | Component::RootDir)
        ) {
            return Err(FileError::InvalidPath(
                "tilde path cannot contain an absolute drive or root".into(),
            ));
        }
        return Ok(home.join(rel));
    }
    Ok(PathBuf::from(raw))
}

fn expand_tilde_str(raw: &str) -> Result<PathBuf, FileError> {
    if raw.starts_with("~/") || raw.starts_with("~\\") {
        let base = directories::BaseDirs::new()
            .ok_or_else(|| FileError::InvalidPath("cannot determine home directory".into()))?;
        return expand_tilde_with_home(raw, base.home_dir());
    }
    Ok(PathBuf::from(raw))
}

fn expand_tilde_path(path: &Path) -> PathBuf {
    if let Some(s) = path.to_str()
        && (s.starts_with("~/") || s.starts_with("~\\"))
        && let Ok(expanded) = expand_tilde_str(s)
    {
        return expanded;
    }
    path.to_path_buf()
}

fn check_windows_prefix(path: &Path) -> Result<(), FileError> {
    if let Some(Component::Prefix(prefix)) = path.components().next() {
        use std::path::Prefix;
        match prefix.kind() {
            Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _) => {
                return Err(FileError::RemoteHostRejected);
            }
            Prefix::DeviceNS(_) | Prefix::Verbatim(_) => {
                return Err(FileError::InvalidPath(
                    "device or non-disk verbatim paths are not allowed".into(),
                ));
            }
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => {
                if !path.is_absolute() {
                    return Err(FileError::InvalidPath(
                        "drive-relative paths are not supported".into(),
                    ));
                }
            }
        }
    }
    if path.has_root() && !path.is_absolute() {
        return Err(FileError::InvalidPath(
            "root-relative paths without a drive prefix are not supported".into(),
        ));
    }
    Ok(())
}

/// 在 Windows 上，`std::fs::canonicalize` 会产出 `\\?\C:\...` verbatim 路径；
/// 直接往 verbatim 路径后拼含 `/` 或 `..` 的相对路径会被 Win32 API 拒绝（verbatim 禁用规范化）。
/// 对普通盘符 verbatim 路径剥掉 `\\?\` 后再拼接，随后再次 `canonicalize` 还原真实路径。
fn join_relative_to_canonical_base(base: &Path, rel: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = base.to_str()
            && let Some(stripped) = s.strip_prefix(r"\\?\")
        {
            let bytes = stripped.as_bytes();
            if bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && bytes[2] == b'\\'
            {
                return Path::new(stripped).join(rel);
            }
        }
    }
    base.join(rel)
}

pub(crate) fn map_io_err(err: io::Error) -> FileError {
    match err.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => FileError::NotFound,
        io::ErrorKind::PermissionDenied => FileError::PermissionDenied,
        io::ErrorKind::InvalidInput | io::ErrorKind::InvalidFilename => {
            FileError::InvalidPath(err.to_string())
        }
        _ => FileError::Io(err.to_string()),
    }
}

pub(crate) fn is_within_allowed_roots(canonical: &Path, cfg: &FilesConfig) -> bool {
    if cfg.allowed_roots.is_empty() {
        return true;
    }
    cfg.allowed_roots.iter().any(|root| {
        let expanded = expand_tilde_path(root);
        std::fs::canonicalize(expanded)
            .map(|canonical_root| canonical.starts_with(&canonical_root))
            .unwrap_or(false)
    })
}

fn resolve_base_dir(cwd: Option<&str>, base_file: Option<&str>) -> Result<PathBuf, FileError> {
    if let Some(bf) = base_file.filter(|s| !s.is_empty()) {
        validate_no_control_chars(bf)?;
        let bf_path = if is_file_uri(bf) {
            PathBuf::from(parse_file_uri_for_os(bf, cfg!(windows))?)
        } else {
            expand_tilde_str(bf)?
        };
        check_windows_prefix(&bf_path)?;
        if bf_path.is_absolute() {
            if let Ok(canon_bf) = std::fs::canonicalize(&bf_path)
                && let Some(parent) = canon_bf.parent()
            {
                return Ok(parent.to_path_buf());
            }
            if let Some(parent) = bf_path.parent()
                && let Ok(canon_parent) = std::fs::canonicalize(parent)
            {
                return Ok(canon_parent);
            }
        }
    }

    if let Some(c) = cwd.filter(|s| !s.is_empty()) {
        validate_no_control_chars(c)?;
        let cwd_path = if is_file_uri(c) {
            PathBuf::from(parse_file_uri_for_os(c, cfg!(windows))?)
        } else {
            expand_tilde_str(c)?
        };
        check_windows_prefix(&cwd_path)?;
        if cwd_path.is_absolute() {
            return std::fs::canonicalize(&cwd_path).map_err(map_io_err);
        }
    }

    Err(FileError::MissingBaseDir)
}

/// 统一的路径解析与安全校验入口，供全部 `/api/files/*` 接口复用。
pub fn resolve_file_path(
    raw_path: &str,
    cwd: Option<&str>,
    base_file: Option<&str>,
    cfg: &FilesConfig,
) -> Result<PathBuf, FileError> {
    if !cfg.enabled {
        return Err(FileError::Disabled);
    }
    if raw_path.is_empty() {
        return Err(FileError::InvalidPath("path is empty".into()));
    }
    validate_no_control_chars(raw_path)?;

    let is_uri = is_file_uri(raw_path);
    let candidate = if is_uri {
        PathBuf::from(parse_file_uri_for_os(raw_path, cfg!(windows))?)
    } else {
        expand_tilde_str(raw_path)?
    };

    check_windows_prefix(&candidate)?;

    let target = if candidate.is_absolute() {
        candidate
    } else if is_uri {
        return Err(FileError::InvalidPath(
            "file:// URI must resolve to an absolute path".into(),
        ));
    } else {
        let base_dir = resolve_base_dir(cwd, base_file)?;
        join_relative_to_canonical_base(&base_dir, &candidate)
    };

    let canonical = std::fs::canonicalize(&target).map_err(map_io_err)?;

    if !is_within_allowed_roots(&canonical, cfg) {
        return Err(FileError::OutsideAllowedRoots);
    }

    let metadata = std::fs::metadata(&canonical).map_err(map_io_err)?;
    if metadata.is_dir() {
        return Err(FileError::IsDirectory);
    }
    if !metadata.is_file() {
        return Err(FileError::NotAFile);
    }

    Ok(canonical)
}

/// 为 HTML 预览票据计算目录作用域 `(scope_root, single_file_guard)`。
///
/// - 当 `cwd` 有效、为目录、不是文件系统根目录且包含 `canonical_file` 时，取 `canonical_cwd`；
/// - 否则取 `canonical_file.parent()`；
/// - 若该父目录本身就是文件系统根目录（如 `/` 或 `C:\`），返回 `single_file_guard = Some(canonical_file)`，
///   禁止票据读取根目录下的其他文件。
pub fn scope_root_for_preview(
    canonical_file: &Path,
    cwd: Option<&str>,
) -> (PathBuf, Option<PathBuf>) {
    if let Some(c) = cwd.filter(|s| !s.is_empty())
        && validate_no_control_chars(c).is_ok()
    {
        let cwd_path = if is_file_uri(c) {
            parse_file_uri_for_os(c, cfg!(windows))
                .ok()
                .map(PathBuf::from)
        } else {
            expand_tilde_str(c).ok()
        };
        if let Some(cwd_path) = cwd_path
            && check_windows_prefix(&cwd_path).is_ok()
            && cwd_path.is_absolute()
            && let Ok(canonical_cwd) = std::fs::canonicalize(&cwd_path)
            && canonical_cwd.is_dir()
            && canonical_cwd.parent().is_some()
            && canonical_file.starts_with(&canonical_cwd)
        {
            return (canonical_cwd, None);
        }
    }

    match canonical_file.parent() {
        Some(parent) => {
            if parent.parent().is_none() {
                (parent.to_path_buf(), Some(canonical_file.to_path_buf()))
            } else {
                (parent.to_path_buf(), None)
            }
        }
        None => (
            canonical_file.to_path_buf(),
            Some(canonical_file.to_path_buf()),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FilesConfig;
    use std::path::{Path, PathBuf};

    fn to_test_file_uri(path: &Path) -> String {
        let raw = path.to_string_lossy();
        let raw = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        let slash = raw.replace('\\', "/");
        let mut encoded = String::new();
        let bytes = slash.as_bytes();
        let drive_prefix = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
        for (idx, &b) in bytes.iter().enumerate() {
            let keep = b.is_ascii_alphanumeric()
                || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/')
                || (drive_prefix && idx == 1 && b == b':');
            if keep {
                encoded.push(b as char);
            } else {
                use std::fmt::Write as _;
                let _ = write!(&mut encoded, "%{b:02X}");
            }
        }
        if encoded.starts_with('/') {
            format!("file://{encoded}")
        } else {
            format!("file:///{encoded}")
        }
    }

    #[test]
    fn resolves_file_uri_and_rejects_remote_hosts_and_control_chars() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("设计 #1").join("截图 01.png");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"\x89PNG\r\n\x1a\n").unwrap();

        let cfg = FilesConfig::default();
        let uri = to_test_file_uri(&file);
        let resolved = resolve_file_path(&format!("{uri}#L10-L20"), None, None, &cfg).unwrap();
        assert_eq!(resolved, std::fs::canonicalize(&file).unwrap());

        let resolved_query =
            resolve_file_path(&format!("{uri}?download=1#L10-L20"), None, None, &cfg).unwrap();
        assert_eq!(resolved_query, std::fs::canonicalize(&file).unwrap());

        let localhost_uri = uri.replacen("file:///", "FILE://LOCALHOST/", 1);
        let resolved_localhost = resolve_file_path(&localhost_uri, None, None, &cfg).unwrap();
        assert_eq!(resolved_localhost, std::fs::canonicalize(&file).unwrap());

        #[cfg(windows)]
        {
            // Verify lowercase drive letter with percent-encoded colon (`file:///c%3A/...`) end-to-end.
            let drive = uri.as_bytes()[8] as char;
            let lower_encoded_uri = format!(
                "file:///{}%3A{}",
                drive.to_ascii_lowercase(),
                &uri[10..]
            );
            let resolved_encoded =
                resolve_file_path(&lower_encoded_uri, None, None, &cfg).unwrap();
            assert_eq!(resolved_encoded, std::fs::canonicalize(&file).unwrap());

            // Reject raw UNC paths and Windows device namespace paths before touching OS/network.
            assert!(matches!(
                resolve_file_path(r"\\evil.com\share\secret.txt", None, None, &cfg),
                Err(FileError::RemoteHostRejected)
            ));
            assert!(matches!(
                resolve_file_path("//evil.com/share/secret.txt", None, None, &cfg),
                Err(FileError::RemoteHostRejected)
            ));
            assert!(matches!(
                resolve_file_path(r"\\.\pipe\test", None, None, &cfg),
                Err(FileError::InvalidPath(_))
            ));
            assert!(matches!(
                resolve_file_path("C:relative.txt", None, None, &cfg),
                Err(FileError::InvalidPath(_))
            ));
            // Drive-less file:// URIs and raw root-relative paths must fail with InvalidPath
            // and never fall back to resolve_base_dir or join onto cwd.
            let dir_str = dir.path().to_str().unwrap();
            assert!(matches!(
                resolve_file_path("file:///etc/passwd", None, None, &cfg),
                Err(FileError::InvalidPath(_))
            ));
            assert!(matches!(
                resolve_file_path("file:///etc/passwd", Some(dir_str), None, &cfg),
                Err(FileError::InvalidPath(_))
            ));
            assert!(matches!(
                resolve_file_path("/Windows/win.ini", None, None, &cfg),
                Err(FileError::InvalidPath(_))
            ));
            assert!(matches!(
                resolve_file_path("/Windows/win.ini", Some(dir_str), None, &cfg),
                Err(FileError::InvalidPath(_))
            ));
            assert!(matches!(
                resolve_file_path(r"\Windows\win.ini", Some(dir_str), None, &cfg),
                Err(FileError::InvalidPath(_))
            ));
        }

        // Raw local filesystem path containing `#` must NOT strip `#1/...`.
        let resolved_raw = resolve_file_path(file.to_str().unwrap(), None, None, &cfg).unwrap();
        assert_eq!(resolved_raw, std::fs::canonicalize(&file).unwrap());

        assert!(matches!(
            resolve_file_path("file://evil.com/share/secret.txt", None, None, &cfg),
            Err(FileError::RemoteHostRejected)
        ));
        assert!(matches!(
            resolve_file_path("file://127.0.0.1/etc/passwd", None, None, &cfg),
            Err(FileError::RemoteHostRejected)
        ));
        assert!(matches!(
            resolve_file_path("file:////evil.com/share/secret.txt", None, None, &cfg),
            Err(FileError::RemoteHostRejected)
        ));
        assert!(matches!(
            resolve_file_path("file:///%5C%5Cevil.com/share/secret.txt", None, None, &cfg),
            Err(FileError::RemoteHostRejected)
        ));
        assert!(matches!(
            resolve_file_path("docs/a.md\0bad", None, None, &cfg),
            Err(FileError::InvalidPath(_))
        ));
        assert!(matches!(
            resolve_file_path("docs/a.md\nbad", None, None, &cfg),
            Err(FileError::InvalidPath(_))
        ));
        assert!(matches!(
            resolve_file_path("docs/a.md\x7fbad", None, None, &cfg),
            Err(FileError::InvalidPath(_))
        ));
        assert!(matches!(
            resolve_file_path("", None, None, &cfg),
            Err(FileError::InvalidPath(_))
        ));
        assert!(matches!(
            resolve_file_path("file:///tmp/a%00b.txt", None, None, &cfg),
            Err(FileError::InvalidPath(_))
        ));
        assert!(matches!(
            resolve_file_path("file:///tmp/a%ZZb.txt", None, None, &cfg),
            Err(FileError::InvalidPath(_))
        ));
    }

    #[test]
    fn parses_windows_and_posix_file_uris() {
        assert_eq!(
            parse_file_uri_for_os("file:///C:/Users/Alice/a.md", true).unwrap(),
            r"C:\Users\Alice\a.md"
        );
        assert_eq!(
            parse_file_uri_for_os("file:///c%3A/Users/Alice/a.md#L10-L20", true).unwrap(),
            r"c:\Users\Alice\a.md"
        );
        assert_eq!(
            parse_file_uri_for_os(
                "file://localhost/C:/dir/%E8%AE%BE%E8%AE%A1%20%231/%E6%88%AA%E5%9B%BE%2001.png?v=1#L5",
                true,
            )
            .unwrap(),
            r"C:\dir\设计 #1\截图 01.png"
        );
        assert_eq!(
            parse_file_uri_for_os("file:///home/u/docs/%E8%AE%BE%E8%AE%A1%20%231/a.md#L10", false)
                .unwrap(),
            "/home/u/docs/设计 #1/a.md"
        );
        assert_eq!(
            parse_file_uri_for_os("file://LOCALHOST/home/u/a.md", false).unwrap(),
            "/home/u/a.md"
        );
        // On POSIX, `/C:/...` must retain its leading `/` so it stays an absolute path.
        assert_eq!(
            parse_file_uri_for_os("file:///C:/foo/bar", false).unwrap(),
            "/C:/foo/bar"
        );
        // On Windows, a file:// URI without a drive prefix must be rejected as InvalidPath.
        assert!(matches!(
            parse_file_uri_for_os("file:///etc/passwd", true),
            Err(FileError::InvalidPath(_))
        ));
        assert!(matches!(
            parse_file_uri_for_os("file:///C:", true),
            Err(FileError::InvalidPath(_))
        ));
        assert!(matches!(
            parse_file_uri_for_os("FILE://evil.com/share/a.md", true),
            Err(FileError::RemoteHostRejected)
        ));
    }

    #[test]
    fn disabled_config_returns_disabled() {
        let cfg = FilesConfig {
            enabled: false,
            ..Default::default()
        };
        assert!(matches!(
            resolve_file_path("/any/path", None, None, &cfg),
            Err(FileError::Disabled)
        ));
    }

    #[test]
    fn relative_path_prefers_base_file_parent_over_cwd_and_enforces_allowed_roots() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let docs = root.path().join("docs");
        let sub = docs.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let a = docs.join("a.md");
        let b = sub.join("b.md");
        let c = outside.path().join("secret.md");
        std::fs::write(&a, "# a").unwrap();
        std::fs::write(&b, "# b").unwrap();
        std::fs::write(&c, "# secret").unwrap();

        let mut cfg = FilesConfig::default();
        let resolved = resolve_file_path(
            "../a.md",
            Some(root.path().to_str().unwrap()),
            Some(b.to_str().unwrap()),
            &cfg,
        )
        .unwrap();
        assert_eq!(resolved, std::fs::canonicalize(&a).unwrap());

        // Also works when base_file is already a canonicalized path (Windows `\\?\` verbatim path).
        let canonical_b = std::fs::canonicalize(&b).unwrap();
        let resolved_from_canon_base = resolve_file_path(
            "../a.md",
            None,
            Some(canonical_b.to_str().unwrap()),
            &cfg,
        )
        .unwrap();
        assert_eq!(resolved_from_canon_base, std::fs::canonicalize(&a).unwrap());

        // Relative path falls back to cwd when base_file is absent or non-absolute.
        let resolved_cwd =
            resolve_file_path("docs/a.md", Some(root.path().to_str().unwrap()), None, &cfg)
                .unwrap();
        assert_eq!(resolved_cwd, std::fs::canonicalize(&a).unwrap());

        let resolved_rel_base = resolve_file_path(
            "docs/a.md",
            Some(root.path().to_str().unwrap()),
            Some("relative/b.md"),
            &cfg,
        )
        .unwrap();
        assert_eq!(resolved_rel_base, std::fs::canonicalize(&a).unwrap());

        // Remote-host file:// URI in base_file must fail immediately instead of falling back to cwd.
        assert!(matches!(
            resolve_file_path(
                "docs/a.md",
                Some(root.path().to_str().unwrap()),
                Some("file://evil.com/share/a.md"),
                &cfg,
            ),
            Err(FileError::RemoteHostRejected)
        ));

        #[cfg(windows)]
        {
            // Raw UNC / device-namespace / drive-relative base_file must return their exact error
            // instead of being swallowed and falling back to cwd.
            assert!(matches!(
                resolve_file_path(
                    "docs/a.md",
                    Some(root.path().to_str().unwrap()),
                    Some(r"\\evil.com\share\a.md"),
                    &cfg,
                ),
                Err(FileError::RemoteHostRejected)
            ));
            assert!(matches!(
                resolve_file_path(
                    "docs/a.md",
                    Some(root.path().to_str().unwrap()),
                    Some("//evil.com/share/a.md"),
                    &cfg,
                ),
                Err(FileError::RemoteHostRejected)
            ));
            assert!(matches!(
                resolve_file_path(
                    "docs/a.md",
                    Some(root.path().to_str().unwrap()),
                    Some(r"\\.\pipe\test"),
                    &cfg,
                ),
                Err(FileError::InvalidPath(_))
            ));
            assert!(matches!(
                resolve_file_path(
                    "docs/a.md",
                    Some(root.path().to_str().unwrap()),
                    Some("C:relative.md"),
                    &cfg,
                ),
                Err(FileError::InvalidPath(_))
            ));
        }

        assert!(matches!(
            resolve_file_path("docs/a.md", None, None, &cfg),
            Err(FileError::MissingBaseDir)
        ));
        assert!(matches!(
            resolve_file_path(docs.to_str().unwrap(), None, None, &cfg),
            Err(FileError::IsDirectory)
        ));
        assert!(matches!(
            resolve_file_path(
                root.path().join("missing.md").to_str().unwrap(),
                None,
                None,
                &cfg
            ),
            Err(FileError::NotFound)
        ));

        cfg.allowed_roots = vec![root.path().to_path_buf()];
        assert_eq!(
            resolve_file_path(a.to_str().unwrap(), None, None, &cfg).unwrap(),
            std::fs::canonicalize(&a).unwrap()
        );
        assert!(matches!(
            resolve_file_path(c.to_str().unwrap(), None, None, &cfg),
            Err(FileError::OutsideAllowedRoots)
        ));

        // Sibling directory sharing the same string prefix must not bypass allowed_roots.
        let parent_dir = tempfile::tempdir().unwrap();
        let allowed_dir = parent_dir.path().join("proj");
        let sibling_dir = parent_dir.path().join("proj-secret");
        std::fs::create_dir_all(&allowed_dir).unwrap();
        std::fs::create_dir_all(&sibling_dir).unwrap();
        let sibling_file = sibling_dir.join("leak.txt");
        std::fs::write(&sibling_file, "secret").unwrap();
        cfg.allowed_roots = vec![allowed_dir];
        assert!(matches!(
            resolve_file_path(sibling_file.to_str().unwrap(), None, None, &cfg),
            Err(FileError::OutsideAllowedRoots)
        ));

        // Nonexistent allowed_roots must fail closed.
        cfg.allowed_roots = vec![parent_dir.path().join("does-not-exist")];
        assert!(matches!(
            resolve_file_path(a.to_str().unwrap(), None, None, &cfg),
            Err(FileError::OutsideAllowedRoots)
        ));
    }

    #[test]
    fn symlink_escaping_allowed_roots_is_rejected() {
        let allowed = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, "top-secret").unwrap();
        let link = allowed.path().join("escape.txt");

        #[cfg(unix)]
        let link_res = std::os::unix::fs::symlink(&secret, &link);
        #[cfg(windows)]
        let link_res = std::os::windows::fs::symlink_file(&secret, &link);

        if let Err(err) = link_res {
            if err.kind() == std::io::ErrorKind::PermissionDenied || err.raw_os_error() == Some(1314)
            {
                return;
            }
            panic!("failed to create symlink for test: {err}");
        }

        let cfg = FilesConfig {
            allowed_roots: vec![allowed.path().to_path_buf()],
            ..Default::default()
        };
        assert!(matches!(
            resolve_file_path(link.to_str().unwrap(), None, None, &cfg),
            Err(FileError::OutsideAllowedRoots)
        ));

        // Directory symlink escaping allowed_roots must also be rejected.
        let dir_link = allowed.path().join("escape_dir");
        #[cfg(unix)]
        let dir_link_res = std::os::unix::fs::symlink(outside.path(), &dir_link);
        #[cfg(windows)]
        let dir_link_res = std::os::windows::fs::symlink_dir(outside.path(), &dir_link);
        if dir_link_res.is_ok() {
            let escaped_via_dir = dir_link.join("secret.txt");
            assert!(matches!(
                resolve_file_path(escaped_via_dir.to_str().unwrap(), None, None, &cfg),
                Err(FileError::OutsideAllowedRoots)
            ));
        }
    }

    #[test]
    fn tilde_expansion_keeps_path_inside_home() {
        let home = Path::new("/home/alice");
        assert_eq!(
            expand_tilde_with_home("~/docs/a.md", home).unwrap(),
            PathBuf::from("/home/alice").join("docs/a.md")
        );
        assert_eq!(
            expand_tilde_with_home("~\\docs\\a.md", home).unwrap(),
            PathBuf::from("/home/alice").join("docs\\a.md")
        );
        assert_eq!(
            expand_tilde_with_home("~//docs/a.md", home).unwrap(),
            PathBuf::from("/home/alice").join("docs/a.md")
        );
        assert_eq!(
            expand_tilde_with_home("~other/a.md", home).unwrap(),
            PathBuf::from("~other/a.md")
        );
    }

    #[test]
    fn preview_scope_root_uses_cwd_when_inside_else_parent_and_never_expands_to_fs_root() {
        let repo = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let doc = repo.path().join("docs").join("report.html");
        let ext = other.path().join("out.html");
        std::fs::create_dir_all(doc.parent().unwrap()).unwrap();
        std::fs::write(&doc, "<h1>ok</h1>").unwrap();
        std::fs::write(&ext, "<h1>ext</h1>").unwrap();

        let canonical_doc = std::fs::canonicalize(&doc).unwrap();
        let canonical_ext = std::fs::canonicalize(&ext).unwrap();

        let (scope_in, guard_in) =
            scope_root_for_preview(&canonical_doc, Some(repo.path().to_str().unwrap()));
        assert_eq!(scope_in, std::fs::canonicalize(repo.path()).unwrap());
        assert!(guard_in.is_none());

        let (scope_out, guard_out) =
            scope_root_for_preview(&canonical_ext, Some(repo.path().to_str().unwrap()));
        assert_eq!(scope_out, std::fs::canonicalize(other.path()).unwrap());
        assert!(guard_out.is_none());

        // Guardrail 1: cwd equal to filesystem root must NOT expand scope_root to fs root.
        let fs_root = canonical_doc.ancestors().last().unwrap().to_path_buf();
        let (scope_root_cwd, guard_root_cwd) =
            scope_root_for_preview(&canonical_doc, Some(fs_root.to_str().unwrap()));
        assert_eq!(scope_root_cwd, canonical_doc.parent().unwrap());
        assert!(guard_root_cwd.is_none());

        // Guardrail 2: file directly under filesystem root gets single_file_guard.
        let root_file = fs_root.join("report.html");
        let (scope_single, guard_single) = scope_root_for_preview(&root_file, None);
        assert_eq!(scope_single, fs_root);
        assert_eq!(guard_single.as_deref(), Some(root_file.as_path()));

        // Guardrail 3: if cwd points to a file instead of a directory, fall back to parent dir.
        let (scope_file_cwd, guard_file_cwd) =
            scope_root_for_preview(&canonical_doc, Some(doc.to_str().unwrap()));
        assert_eq!(scope_file_cwd, canonical_doc.parent().unwrap());
        assert!(guard_file_cwd.is_none());

        // Guardrail 4: relative cwd (e.g. "." or "..") must NOT resolve against the server
        // process's own working directory to widen scope_root; it must fall back to parent dir.
        let proc_cwd = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        let nested_in_proc_cwd = proc_cwd.join("nested").join("report.html");
        let (scope_rel_dot, guard_rel_dot) =
            scope_root_for_preview(&nested_in_proc_cwd, Some("."));
        assert_eq!(scope_rel_dot, proc_cwd.join("nested"));
        assert!(guard_rel_dot.is_none());

        let (scope_rel_dotdot, guard_rel_dotdot) =
            scope_root_for_preview(&nested_in_proc_cwd, Some(".."));
        assert_eq!(scope_rel_dotdot, proc_cwd.join("nested"));
        assert!(guard_rel_dotdot.is_none());
    }
}
