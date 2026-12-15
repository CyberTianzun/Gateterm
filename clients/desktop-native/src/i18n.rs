use serde::{Deserialize, Serialize};

use crate::client::api::{FileApiError, FileKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LanguagePref {
    #[default]
    Auto,
    #[serde(rename = "zh-CN", alias = "zh")]
    ZhCn,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locale {
    ZhCn,
    En,
}

impl Locale {
    pub fn system() -> Self {
        let tag = sys_locale::get_locale().unwrap_or_default().to_ascii_lowercase();
        if tag.starts_with("zh") {
            Self::ZhCn
        } else {
            Self::En
        }
    }

    pub fn is_zh(self) -> bool {
        matches!(self, Self::ZhCn)
    }

    pub fn pick<'a>(self, zh: &'a str, en: &'a str) -> &'a str {
        match self {
            Self::ZhCn => zh,
            Self::En => en,
        }
    }

    pub fn t<'a>(self, zh: &'a str, en: &'a str) -> &'a str {
        self.pick(zh, en)
    }

    pub fn file_kind_label(self, kind: FileKind) -> &'static str {
        match kind {
            FileKind::Image => self.pick("图片", "Image"),
            FileKind::Markdown => "Markdown",
            FileKind::Html => "HTML",
            FileKind::Text => self.pick("文本", "Text"),
            FileKind::Binary => self.pick("二进制", "Binary"),
        }
    }

    pub fn file_api_error_message(self, err: &FileApiError) -> String {
        match err {
            FileApiError::UnsupportedServer => self
                .pick(
                    "当前服务端版本暂不支持远程文件查看，请升级服务端。",
                    "This server version does not support remote file viewing yet. Please upgrade gateterm-server.",
                )
                .to_string(),
            FileApiError::NotFound { .. } => self
                .pick(
                    "文件不存在或已被移除。",
                    "File not found or has been removed.",
                )
                .to_string(),
            FileApiError::Disabled { .. } => self
                .pick(
                    "服务端已关闭远程文件查看功能（[files].enabled = false）。",
                    "Remote file viewing is disabled on this server ([files].enabled = false).",
                )
                .to_string(),
            FileApiError::OutsideAllowedRoots { .. } => self
                .pick(
                    "该路径不在服务端允许访问的目录白名单内。",
                    "This path is outside the server's allowed directories.",
                )
                .to_string(),
            FileApiError::PermissionDenied { .. } => self
                .pick(
                    "服务端进程无权读取该文件，请检查文件权限。",
                    "Permission denied: the server process does not have permission to read this file.",
                )
                .to_string(),
            FileApiError::TooLarge { limit: Some(limit), .. } => match self {
                Self::ZhCn => format!("文件过大，超出服务端在线预览上限（{}）。", format_bytes(*limit)),
                Self::En => format!("File is too large for inline preview (server limit: {}).", format_bytes(*limit)),
            },
            FileApiError::TooLarge { limit: None, .. } => self
                .pick(
                    "文件过大，超出服务端在线预览上限。",
                    "File is too large for inline preview.",
                )
                .to_string(),
            FileApiError::Binary { .. } => self
                .pick(
                    "暂不支持在线预览此二进制文件。",
                    "Inline preview is not supported for this binary file.",
                )
                .to_string(),
            FileApiError::IsDirectory { .. } => self
                .pick(
                    "目标路径是一个目录，暂不支持直接预览目录。",
                    "This path points to a directory; directory browsing is not available yet.",
                )
                .to_string(),
            FileApiError::NotAFile { .. } => self
                .pick(
                    "目标路径不是普通文件，无法预览。",
                    "Target path is not a regular file.",
                )
                .to_string(),
            FileApiError::RemoteHostRejected { .. } => self
                .pick(
                    "拒绝访问指向远程主机的 file:// 链接。",
                    "Refused file:// URI pointing to a remote host.",
                )
                .to_string(),
            FileApiError::MissingBaseDir { .. } => self
                .pick(
                    "缺少工作目录上下文，无法解析此相对路径。",
                    "Cannot resolve relative path without a working directory context.",
                )
                .to_string(),
            FileApiError::InvalidPath { .. } => self
                .pick("无效的文件路径。", "Invalid file path.")
                .to_string(),
            FileApiError::Unauthorized { .. } => self
                .pick(
                    "身份验证失败，请检查服务器访问令牌。",
                    "Authentication failed. Check the server access token.",
                )
                .to_string(),
            FileApiError::Http { status, message } => match self {
                Self::ZhCn => format!("加载远程文件失败（HTTP {status}）：{message}"),
                Self::En => format!("Failed to load remote file (HTTP {status}): {message}"),
            },
            FileApiError::Network(msg) => match self {
                Self::ZhCn => format!("无法连接服务端读取文件：{msg}"),
                Self::En => format!("Could not fetch remote file: {msg}"),
            },
        }
    }

    pub fn open_path_title(self) -> &'static str {
        self.pick("打开文件路径", "Open File Path")
    }

    pub fn open_path_tooltip(self) -> &'static str {
        self.pick(
            "打开文件路径 (Ctrl+Shift+O)",
            "Open File Path (Ctrl+Shift+O)",
        )
    }

    pub fn open_path_placeholder(self, server_os: &str) -> &'static str {
        if server_os.trim().eq_ignore_ascii_case("windows") {
            r"D:\project\out\report.html:42"
        } else {
            self.pick(
                "/tmp/report.html 或 docs/spec.md#L10",
                "/tmp/report.html or docs/spec.md#L10",
            )
        }
    }

    pub fn open_path_base_cwd_hint(self, cwd: &str) -> String {
        match self {
            Self::ZhCn => format!("相对路径基准：{cwd}"),
            Self::En => format!("Relative to: {cwd}"),
        }
    }

    pub fn open_path_paste_label(self) -> &'static str {
        self.pick("粘贴", "Paste")
    }

    pub fn open_path_clear_label(self) -> &'static str {
        self.pick("清空", "Clear")
    }

    pub fn open_path_cancel_label(self) -> &'static str {
        self.pick("取消", "Cancel")
    }

    pub fn open_path_open_label(self, submitting: bool) -> &'static str {
        if submitting {
            self.pick("正在打开…", "Opening…")
        } else {
            self.pick("打开", "Open")
        }
    }

    pub fn open_path_invalid_path_message(self) -> String {
        self.file_api_error_message(&FileApiError::InvalidPath {
            message: String::new(),
        })
    }

    pub fn open_path_clipboard_empty_message(self) -> &'static str {
        self.pick(
            "无法读取剪贴板文本，请直接按 Ctrl+V / Cmd+V 粘贴。",
            "No text found on clipboard. Press Ctrl+V / Cmd+V to paste.",
        )
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GiB", b / GB)
    } else if b >= MB {
        format!("{:.1} MiB", b / MB)
    } else if b >= KB {
        format!("{:.1} KiB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

impl LanguagePref {
    pub const ALL: [Self; 3] = [Self::Auto, Self::ZhCn, Self::En];

    pub fn resolve(self) -> Locale {
        match self {
            Self::Auto => Locale::system(),
            Self::ZhCn => Locale::ZhCn,
            Self::En => Locale::En,
        }
    }

    pub fn label(self, locale: Locale) -> &'static str {
        match self {
            Self::Auto => locale.pick("跟随系统", "System Default"),
            Self::ZhCn => "简体中文",
            Self::En => "English",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_pref_resolves_explicit_locales() {
        assert_eq!(LanguagePref::ZhCn.resolve(), Locale::ZhCn);
        assert_eq!(LanguagePref::En.resolve(), Locale::En);
        assert_eq!(Locale::ZhCn.pick("终端", "Terminal"), "终端");
        assert_eq!(Locale::En.pick("终端", "Terminal"), "Terminal");
        assert_eq!(Locale::En.file_kind_label(FileKind::Image), "Image");
        assert_eq!(Locale::ZhCn.file_kind_label(FileKind::Image), "图片");
        assert!(
            Locale::En
                .file_api_error_message(&FileApiError::UnsupportedServer)
                .contains("upgrade")
        );
        assert!(
            Locale::En
                .file_api_error_message(&FileApiError::TooLarge {
                    limit: Some(2 * 1024 * 1024),
                    message: "too large".into(),
                })
                .contains("2.0 MiB")
        );
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(Locale::ZhCn.open_path_title(), "打开文件路径");
        assert_eq!(Locale::En.open_path_title(), "Open File Path");
        assert_eq!(
            Locale::En.open_path_placeholder("windows"),
            r"D:\project\out\report.html:42"
        );
        assert!(Locale::En.open_path_placeholder("linux").contains("/tmp/report.html"));
        assert_eq!(
            Locale::ZhCn.open_path_base_cwd_hint("/srv/app"),
            "相对路径基准：/srv/app"
        );
        assert_eq!(
            Locale::En.open_path_base_cwd_hint("/srv/app"),
            "Relative to: /srv/app"
        );
        assert_eq!(Locale::En.open_path_open_label(false), "Open");
        assert_eq!(Locale::En.open_path_open_label(true), "Opening…");
    }
}
