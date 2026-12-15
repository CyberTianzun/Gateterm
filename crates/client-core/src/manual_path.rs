use crate::markdown::{FileLinkTarget, is_safe_local_file_uri, parse_file_link_target};

fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    haystack
        .get(..prefix.len())
        .is_some_and(|slice| slice.eq_ignore_ascii_case(prefix))
}

fn is_box_drawing_border(c: char) -> bool {
    matches!(c, '│' | '┃' | '┆' | '┇' | '┊' | '┋')
}

fn is_wrapper_quote(c: char) -> bool {
    matches!(
        c,
        '`' | '"' | '\'' | '“' | '”' | '‘' | '’' | '「' | '」' | '『' | '』' | '【' | '】' | '《' | '》'
    )
}

fn is_windows_drive_anchor(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
}

fn strip_multiline_box_borders(mut s: &str) -> &str {
    loop {
        let prev_len = s.len();
        s = s.trim();
        if s.len() >= 2 && s.starts_with('|') && s.ends_with('|') {
            s = s[1..s.len() - 1].trim();
        }
        s = s.trim_matches(is_box_drawing_border).trim();
        if s.len() == prev_len {
            return s;
        }
    }
}

fn starts_fresh_path_anchor(s: &str) -> bool {
    starts_with_ignore_ascii_case(s, "file://")
        || s.starts_with("~/")
        || s.starts_with("~\\")
        || s.starts_with("./")
        || s.starts_with("../")
        || s.starts_with('/')
        || is_windows_drive_anchor(s)
}

fn last_segment_has_ascii_ext(s: &str) -> bool {
    let seg = s.rsplit(['/', '\\']).next().unwrap_or(s);
    let base = seg.split([':', '#']).next().unwrap_or(seg);
    let cleaned = base.trim_end_matches(|c: char| {
        is_wrapper_quote(c)
            || matches!(
                c,
                '.' | ',' | ';' | '!' | '?' | '。' | '、' | '，' | '；' | '！' | '？' | '：'
                    | ')' | ']' | '}' | '）'
            )
    });
    let Some(dot_idx) = cleaned.rfind('.') else {
        return false;
    };
    let stem = &cleaned[..dot_idx];
    let ext = &cleaned[dot_idx + 1..];
    !stem.is_empty()
        && !stem.bytes().all(|b| b == b'.')
        && !ext.is_empty()
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Joins multi-line soft-wrapped terminal or TUI box path text into a single-line candidate.
pub fn join_soft_wrapped_path_input(raw: &str) -> String {
    if !raw.contains(['\r', '\n']) {
        return raw.trim().to_string();
    }
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = normalized
        .split('\n')
        .map(strip_multiline_box_borders)
        .filter(|line| !line.is_empty());

    let Some(first) = lines.next() else {
        return String::new();
    };
    let mut acc = first.to_string();
    for next in lines {
        let trailing_sep = acc.ends_with('/') || acc.ends_with('\\');
        if !trailing_sep
            && (starts_fresh_path_anchor(next)
                || (last_segment_has_ascii_ext(&acc) && next.chars().any(char::is_whitespace)))
        {
            break;
        }
        acc.push_str(next);
    }
    acc
}

fn strip_quote_wrappers(mut s: &str) -> &str {
    loop {
        let next = s.trim().trim_matches(is_wrapper_quote).trim();
        if next.len() == s.len() {
            return next;
        }
        s = next;
    }
}

fn strip_outer_wrappers(mut s: &str) -> &str {
    loop {
        let prev_len = s.len();
        s = strip_quote_wrappers(s);
        if s.len() >= 2 && s.starts_with('|') && s.ends_with('|') {
            s = s[1..s.len() - 1].trim();
        } else if s.chars().next().is_some_and(is_box_drawing_border)
            && s.chars().next_back().is_some_and(is_box_drawing_border)
            && s.chars().count() >= 2
        {
            s = s.trim_matches(is_box_drawing_border).trim();
        }
        if s.len() == prev_len {
            return s;
        }
    }
}

fn is_anchor_left_boundary(prev: Option<char>) -> bool {
    prev.is_none_or(|c| {
        c.is_whitespace()
            || is_wrapper_quote(c)
            || is_box_drawing_border(c)
            || matches!(
                c,
                ':' | '：'
                    | ';' | '；'
                    | ',' | '，'
                    | '、' | '。'
                    | '!' | '！'
                    | '?' | '？'
                    | '(' | '（'
                    | '[' | '{'
                    | '<' | '>'
                    | '=' | '|'
            )
    })
}

fn is_drive_or_scheme_left_boundary(prev: Option<char>) -> bool {
    prev.is_none_or(|c| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '/' | '\\'))
}

fn starts_with_rejected_scheme(rest: &str) -> bool {
    for scheme in [
        "https://",
        "http://",
        "mailto:",
        "javascript:",
        "vbscript:",
        "data:",
        "about:",
        "blob:",
    ] {
        if starts_with_ignore_ascii_case(rest, scheme) {
            return true;
        }
    }
    let bytes = rest.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_alphabetic) {
        return false;
    }
    let scheme_len = bytes
        .iter()
        .take_while(|&&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        .count();
    if scheme_len >= 2 && rest[scheme_len..].starts_with("://") {
        return !rest[..scheme_len].eq_ignore_ascii_case("file");
    }
    false
}

fn contains_windows_drive_anchor(s: &str) -> bool {
    let mut prev = None;
    for (idx, ch) in s.char_indices() {
        let rest = &s[idx..];
        if is_drive_or_scheme_left_boundary(prev) {
            if starts_with_rejected_scheme(rest) || starts_with_ignore_ascii_case(rest, "file://") {
                return false;
            }
            if is_windows_drive_anchor(rest) {
                return true;
            }
        }
        prev = Some(ch);
    }
    false
}

fn normalize_windows_double_backslashes(s: &str) -> String {
    if s.as_bytes().get(2..4) != Some(b"\\\\") {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut prev_backslash = false;
    for ch in s.chars() {
        if ch == '\\' {
            if !prev_backslash {
                out.push('\\');
            }
            prev_backslash = true;
        } else {
            prev_backslash = false;
            out.push(ch);
        }
    }
    out
}

fn extract_prefixed_candidate(s: &str, is_windows: bool) -> Option<String> {
    let mut prev = None;
    let mut win_home_or_rel = None;

    for (idx, ch) in s.char_indices() {
        let rest = &s[idx..];

        if is_drive_or_scheme_left_boundary(prev) {
            if starts_with_rejected_scheme(rest) {
                return None;
            }
            if starts_with_ignore_ascii_case(rest, "file://") {
                return is_safe_local_file_uri(rest).then(|| rest.to_string());
            }
        }

        if is_anchor_left_boundary(prev)
            && (rest.starts_with("\\\\") || rest.starts_with("//") || rest.starts_with("/\\"))
        {
            return None;
        }

        if is_windows {
            if is_drive_or_scheme_left_boundary(prev) && is_windows_drive_anchor(rest) {
                return Some(normalize_windows_double_backslashes(rest));
            }
            if win_home_or_rel.is_none()
                && is_anchor_left_boundary(prev)
                && (rest.starts_with("~/")
                    || rest.starts_with("~\\")
                    || rest.starts_with("./")
                    || rest.starts_with(".\\")
                    || rest.starts_with("../")
                    || rest.starts_with("..\\"))
            {
                win_home_or_rel = Some(idx);
            }
        } else if is_anchor_left_boundary(prev)
            && (rest.starts_with("~/")
                || rest.starts_with("./")
                || rest.starts_with("../")
                || rest.starts_with('/'))
        {
            return Some(rest.to_string());
        }

        prev = Some(ch);
    }

    if let Some(idx) = win_home_or_rel {
        return Some(s[idx..].to_string());
    }

    if s.starts_with("//")
        || s.starts_with('\\')
        || s.starts_with(r"/\")
        || s.starts_with('#')
        || s.starts_with('?')
    {
        return None;
    }

    Some(s.to_string())
}

fn matching_open_bracket(close: char) -> Option<char> {
    match close {
        ')' => Some('('),
        ']' => Some('['),
        '}' => Some('{'),
        '）' => Some('（'),
        _ => None,
    }
}

fn strip_suffix_noise(mut s: &str) -> &str {
    loop {
        s = s.trim();
        let Some(last) = s.chars().next_back() else {
            return s;
        };
        let strip = if is_wrapper_quote(last)
            || matches!(
                last,
                '。' | '、' | '，' | '；' | '！' | '？' | ',' | ';' | '!' | '?' | '：'
            )
        {
            true
        } else if last == '.' {
            let last_seg = s.rsplit(['/', '\\']).next().unwrap_or(s);
            last_seg != "." && last_seg != ".."
        } else if last == ':' {
            !(s.len() == 2 && s.as_bytes()[0].is_ascii_alphabetic())
        } else if let Some(open) = matching_open_bracket(last) {
            let open_count = s.chars().filter(|&c| c == open).count();
            let close_count = s.chars().filter(|&c| c == last).count();
            close_count > open_count
        } else {
            false
        };

        if strip {
            s = &s[..s.len() - last.len_utf8()];
        } else {
            return s;
        }
    }
}

fn strip_inner_path_wrappers(mut s: &str) -> &str {
    loop {
        let prev_len = s.len();
        s = strip_quote_wrappers(s);
        if let Some(last) = s.chars().next_back()
            && let Some(open) = matching_open_bracket(last)
        {
            let open_count = s.chars().filter(|&c| c == open).count();
            let close_count = s.chars().filter(|&c| c == last).count();
            if close_count > open_count {
                s = s[..s.len() - last.len_utf8()].trim();
            }
        }
        if s.len() == prev_len {
            return s;
        }
    }
}

fn parse_and_validate_candidate(raw_candidate: &str) -> Option<(&str, FileLinkTarget)> {
    let cleaned = strip_suffix_noise(raw_candidate);
    if cleaned.is_empty() {
        return None;
    }

    let mut target = parse_file_link_target(cleaned);
    let inner = strip_inner_path_wrappers(&target.raw_path);
    if inner.len() != target.raw_path.len() {
        target.raw_path = inner.to_string();
    }

    let path = target.raw_path.as_str();
    if path.is_empty() {
        return None;
    }
    if starts_with_ignore_ascii_case(path, "file://") {
        if !is_safe_local_file_uri(path) {
            return None;
        }
        return Some((cleaned, target));
    }
    if path.starts_with("//")
        || path.starts_with('\\')
        || path.starts_with(r"/\")
        || path.starts_with('#')
        || path.starts_with('?')
        || starts_with_rejected_scheme(path)
    {
        return None;
    }
    if !path.starts_with('/') && !is_windows_drive_anchor(path) {
        let first_delim = path.find(['/', '\\', '?', '#']).unwrap_or(path.len());
        if path[..first_delim].contains(':') {
            return None;
        }
    }

    Some((cleaned, target))
}

fn build_whitespace_fallback(cleaned: &str, primary: &FileLinkTarget) -> Option<FileLinkTarget> {
    if !primary.raw_path.chars().any(char::is_whitespace) {
        return None;
    }

    let mut ws_runs = Vec::new();
    let mut in_ws = false;
    for (idx, ch) in cleaned.char_indices() {
        if ch.is_whitespace() {
            if !in_ws && idx > 0 {
                ws_runs.push(idx);
            }
            in_ws = true;
        } else {
            in_ws = false;
        }
    }
    if ws_runs.is_empty() {
        return None;
    }

    let primary_has_ext = last_segment_has_ascii_ext(&primary.raw_path);
    let cut_idx = if let Some(&ext_ws_idx) = ws_runs
        .iter()
        .find(|&&idx| last_segment_has_ascii_ext(&cleaned[..idx]))
    {
        ext_ws_idx
    } else {
        if primary_has_ext {
            return None;
        }
        let last_ws_idx = *ws_runs.last()?;
        if cleaned[last_ws_idx..].contains(['/', '\\']) {
            return None;
        }
        last_ws_idx
    };

    let (_, fallback) = parse_and_validate_candidate(&cleaned[..cut_idx])?;
    (fallback.raw_path != primary.raw_path).then_some(fallback)
}

/// Normalizes manually pasted or selected path text into 0, 1, or 2 [`FileLinkTarget`] candidates.
pub fn normalize_manual_file_input(raw: &str, server_os: &str) -> Vec<FileLinkTarget> {
    if raw
        .chars()
        .any(|c| !matches!(c, '\t' | '\r' | '\n') && (c <= '\x1f' || c == '\x7f' || c.is_control()))
    {
        return Vec::new();
    }

    let tab_replaced;
    let sanitized = if raw.contains('\t') {
        tab_replaced = raw.replace('\t', " ");
        tab_replaced.as_str()
    } else {
        raw
    };

    let joined = join_soft_wrapped_path_input(sanitized);
    let unwrapped = strip_outer_wrappers(&joined);
    if unwrapped.is_empty() {
        return Vec::new();
    }

    let os_trimmed = server_os.trim();
    let is_windows = if os_trimmed.is_empty() {
        contains_windows_drive_anchor(unwrapped)
    } else {
        os_trimmed.eq_ignore_ascii_case("windows")
    };

    let Some(prefixed) = extract_prefixed_candidate(unwrapped, is_windows) else {
        return Vec::new();
    };
    let Some((cleaned, primary)) = parse_and_validate_candidate(&prefixed) else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(2);
    if let Some(fallback) = build_whitespace_fallback(cleaned, &primary) {
        out.push(primary);
        out.push(fallback);
    } else {
        out.push(primary);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_prefix_and_suffix_cleanup_and_balanced_parens() {
        assert_eq!(
            normalize_manual_file_input("文件已保存到：/tmp/out/report.html。", "linux"),
            vec![FileLinkTarget {
                raw_path: "/tmp/out/report.html".into(),
                line_start: None,
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input("(见 /tmp/shot (1).png)", "macos"),
            vec![FileLinkTarget {
                raw_path: "/tmp/shot (1).png".into(),
                line_start: None,
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input("查看 `/tmp/src/main.rs`:42:8。", "linux"),
            vec![FileLinkTarget {
                raw_path: "/tmp/src/main.rs".into(),
                line_start: Some(42),
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input("- ./docs/spec.md#L10-L20,", "linux"),
            vec![FileLinkTarget {
                raw_path: "./docs/spec.md".into(),
                line_start: Some(10),
                line_end: Some(20),
            }]
        );
        assert_eq!(
            normalize_manual_file_input("路径: ~/notes/todo.md:", "macos"),
            vec![FileLinkTarget {
                raw_path: "~/notes/todo.md".into(),
                line_start: None,
                line_end: None,
            }]
        );
    }

    #[test]
    fn windows_drive_anchor_glued_cjk_and_double_backslash_normalization() {
        assert_eq!(
            normalize_manual_file_input(r#"文件保存在D:\\online\\Octoterm\\docs\\a.md"#, "windows"),
            vec![FileLinkTarget {
                raw_path: r"D:\online\Octoterm\docs\a.md".into(),
                line_start: None,
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input(r#"Saved `"C:/Users/admin/a.rs"`:10-20."#, "windows"),
            vec![FileLinkTarget {
                raw_path: "C:/Users/admin/a.rs".into(),
                line_start: Some(10),
                line_end: Some(20),
            }]
        );
    }

    #[test]
    fn soft_wrap_box_borders_join_without_merging_distinct_paths() {
        let wrapped = "│ /Users/hiro/very/long/re │\r\n│ port.html                │";
        assert_eq!(
            join_soft_wrapped_path_input(wrapped),
            "/Users/hiro/very/long/report.html"
        );
        let two_files = "/tmp/first.png\n/tmp/second.png";
        assert_eq!(join_soft_wrapped_path_input(two_files), "/tmp/first.png");
    }

    #[test]
    fn generates_at_most_one_whitespace_fallback_preserving_program_files() {
        assert_eq!(
            normalize_manual_file_input("/tmp/report.html 已生成完毕", "linux"),
            vec![
                FileLinkTarget {
                    raw_path: "/tmp/report.html 已生成完毕".into(),
                    line_start: None,
                    line_end: None,
                },
                FileLinkTarget {
                    raw_path: "/tmp/report.html".into(),
                    line_start: None,
                    line_end: None,
                },
            ]
        );
        assert_eq!(
            normalize_manual_file_input(r"C:\Program Files\App\out.png (240KB)", "windows"),
            vec![
                FileLinkTarget {
                    raw_path: r"C:\Program Files\App\out.png (240KB)".into(),
                    line_start: None,
                    line_end: None,
                },
                FileLinkTarget {
                    raw_path: r"C:\Program Files\App\out.png".into(),
                    line_start: None,
                    line_end: None,
                },
            ]
        );
    }

    #[test]
    fn rejects_external_urls_remote_file_uris_unc_and_control_chars() {
        for bad in [
            "",
            "   ",
            "https://evil.com/a.html",
            "See http://example.com/a.png",
            "mailto:D:/secret",
            "file://evil.com/share/a.txt",
            "file:////evil/share/a.txt",
            r"\\evil\share\a.txt",
            r"See \\evil\share\a.txt",
            "//evil/share/a.txt",
            "See //evil/share/a.txt",
            "https://example.com/?next=file:///etc/passwd",
            "javascript:alert(1)",
            "ftp://evil.com/a.txt",
            "file:///tmp/bad%00.txt",
            "/tmp/bad\0path.txt",
        ] {
            assert!(
                normalize_manual_file_input(bad, "windows").is_empty(),
                "expected empty for {bad:?}"
            );
            assert!(
                normalize_manual_file_input(bad, "linux").is_empty(),
                "expected empty for {bad:?}"
            );
        }
    }

    #[test]
    fn soft_wrap_ascii_pipes_trailing_separators_and_extension_prose_stop() {
        assert_eq!(
            join_soft_wrapped_path_input("  /tmp/single.png  "),
            "/tmp/single.png"
        );
        assert_eq!(
            join_soft_wrapped_path_input("/Users/hiro/very/long/\n  path/to/report.html"),
            "/Users/hiro/very/long/path/to/report.html"
        );
        assert_eq!(
            normalize_manual_file_input(
                "| D:\\online\\Octoterm\\\n| docs\\protocol.md |",
                "windows"
            ),
            vec![FileLinkTarget {
                raw_path: r"D:\online\Octoterm\docs\protocol.md".into(),
                line_start: None,
                line_end: None,
            }]
        );
        assert_eq!(
            join_soft_wrapped_path_input("/tmp/report.html\nGenerated in 1.2s"),
            "/tmp/report.html"
        );
        for second in [
            "file:///tmp/second.png",
            "~/second.png",
            r"~\second.png",
            "./second.png",
            "../second.png",
            r"D:\second.png",
            "C:/second.png",
        ] {
            let input = format!("/tmp/first.png\n{second}");
            assert_eq!(
                join_soft_wrapped_path_input(&input),
                "/tmp/first.png",
                "should not merge fresh anchor {second:?}"
            );
        }
    }

    #[test]
    fn handles_cjk_wrappers_balanced_brackets_relative_paths_file_uris_and_empty_os() {
        assert_eq!(
            normalize_manual_file_input("「/tmp/out/report.html」", "linux"),
            vec![FileLinkTarget {
                raw_path: "/tmp/out/report.html".into(),
                line_start: None,
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input("『/tmp/a.md』:15", "linux"),
            vec![FileLinkTarget {
                raw_path: "/tmp/a.md".into(),
                line_start: Some(15),
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input("See [/app/routes/[id]/page.tsx]", "linux"),
            vec![FileLinkTarget {
                raw_path: "/app/routes/[id]/page.tsx".into(),
                line_start: None,
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input("（见 /tmp/结果 (v1).html）", "linux"),
            vec![FileLinkTarget {
                raw_path: "/tmp/结果 (v1).html".into(),
                line_start: None,
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input("docs/protocol.md:20", "linux"),
            vec![FileLinkTarget {
                raw_path: "docs/protocol.md".into(),
                line_start: Some(20),
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input(r"crates\server\Cargo.toml", "windows"),
            vec![FileLinkTarget {
                raw_path: r"crates\server\Cargo.toml".into(),
                line_start: None,
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input("文档/方案.md", "linux"),
            vec![FileLinkTarget {
                raw_path: "文档/方案.md".into(),
                line_start: None,
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input(r"结果: E:\tmp\report.html:25", ""),
            vec![FileLinkTarget {
                raw_path: r"E:\tmp\report.html".into(),
                line_start: Some(25),
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input("Output -> /tmp/out/report.html.", ""),
            vec![FileLinkTarget {
                raw_path: "/tmp/out/report.html".into(),
                line_start: None,
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input("See file:///tmp/report.html#L12.", "linux"),
            vec![FileLinkTarget {
                raw_path: "file:///tmp/report.html".into(),
                line_start: Some(12),
                line_end: None,
            }]
        );
        assert!(normalize_manual_file_input("file:///,", "linux").is_empty());
        assert_eq!(
            normalize_manual_file_input("..", "linux"),
            vec![FileLinkTarget {
                raw_path: "..".into(),
                line_start: None,
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input("modified:\t/tmp/report.html", "linux"),
            vec![FileLinkTarget {
                raw_path: "/tmp/report.html".into(),
                line_start: None,
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input(r"C:\Program Files\app\out.png (240 KB)", "windows"),
            vec![
                FileLinkTarget {
                    raw_path: r"C:\Program Files\app\out.png (240 KB)".into(),
                    line_start: None,
                    line_end: None,
                },
                FileLinkTarget {
                    raw_path: r"C:\Program Files\app\out.png".into(),
                    line_start: None,
                    line_end: None,
                },
            ]
        );
        assert_eq!(
            normalize_manual_file_input("(见 /tmp/shot (1).png):42", "macos"),
            vec![FileLinkTarget {
                raw_path: "/tmp/shot (1).png".into(),
                line_start: Some(42),
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input("/Users/me/我的文档/方案 v2.md", "macos"),
            vec![FileLinkTarget {
                raw_path: "/Users/me/我的文档/方案 v2.md".into(),
                line_start: None,
                line_end: None,
            }]
        );
        assert_eq!(
            normalize_manual_file_input(r"C:\Program Files\app\shot (1).png", "windows"),
            vec![FileLinkTarget {
                raw_path: r"C:\Program Files\app\shot (1).png".into(),
                line_start: None,
                line_end: None,
            }]
        );
    }
}
