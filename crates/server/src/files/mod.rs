//! 远程只读文件查看器服务端：路径解析、目录白名单、文件分类、预览票据与 HTTP 路由。

pub mod classify;
pub mod path;
pub mod routes;
pub mod tickets;

pub use classify::{classify_file, mime_for_preview_path, FileClassification, FileKind};
pub use path::{resolve_file_path, scope_root_for_preview};
pub use tickets::{PreviewScope, PreviewTicketStore};

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileError {
    Disabled,
    InvalidPath(String),
    RemoteHostRejected,
    MissingBaseDir,
    NotFound,
    IsDirectory,
    NotAFile,
    OutsideAllowedRoots,
    PermissionDenied,
    TooLarge { limit: u64 },
    BinaryNotContent,
    Io(String),
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => f.write_str("remote file viewing is disabled"),
            Self::InvalidPath(msg) => write!(f, "invalid file path: {msg}"),
            Self::RemoteHostRejected => f.write_str("remote file:// hosts are not allowed"),
            Self::MissingBaseDir => f.write_str("relative path requires base_file or cwd"),
            Self::NotFound => f.write_str("file not found"),
            Self::IsDirectory => f.write_str("path points to a directory"),
            Self::NotAFile => f.write_str("path is not a regular file"),
            Self::OutsideAllowedRoots => f.write_str("path is outside configured allowed_roots"),
            Self::PermissionDenied => f.write_str("permission denied"),
            Self::TooLarge { limit } => write!(f, "file exceeds size limit of {limit} bytes"),
            Self::BinaryNotContent => f.write_str("binary file cannot be served via content API"),
            Self::Io(msg) => write!(f, "i/o error: {msg}"),
        }
    }
}

impl std::error::Error for FileError {}
