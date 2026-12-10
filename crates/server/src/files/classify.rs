use std::path::Path;

use serde::{Deserialize, Serialize};

const MAX_HEAD_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FileKind {
    Image,
    Markdown,
    Html,
    Text,
    Binary,
}

impl FileKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Markdown => "markdown",
            Self::Html => "html",
            Self::Text => "text",
            Self::Binary => "binary",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileClassification {
    pub kind: FileKind,
    pub mime: &'static str,
    pub is_svg: bool,
}

const BINARY_CLASSIFICATION: FileClassification = FileClassification {
    kind: FileKind::Binary,
    mime: "application/octet-stream",
    is_svg: false,
};

const TEXT_CLASSIFICATION: FileClassification = FileClassification {
    kind: FileKind::Text,
    mime: "text/plain; charset=utf-8",
    is_svg: false,
};

fn is_avif_magic(head: &[u8]) -> bool {
    if head.len() < 12 || &head[4..8] != b"ftyp" {
        return false;
    }
    let major = &head[8..12];
    if major == b"avif" || major == b"avis" {
        return true;
    }
    let box_len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let end = if box_len >= 16 {
        box_len.min(head.len())
    } else {
        head.len()
    };
    if end > 16 {
        return head[16..end]
            .as_chunks::<4>()
            .0
            .iter()
            .any(|brand| brand == b"avif" || brand == b"avis");
    }
    false
}

/// 高置信度光栅图魔数（不会误伤普通纯文本）。
fn detect_strong_image_magic(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if is_avif_magic(head) {
        return Some("image/avif");
    }
    None
}

/// 配合光栅图片扩展名使用的完整魔数校验（含 GIF / BMP / ICO）。
fn detect_raster_image_magic(head: &[u8]) -> Option<&'static str> {
    if let Some(mime) = detect_strong_image_magic(head) {
        return Some(mime);
    }
    if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if head.starts_with(b"BM") {
        return Some("image/bmp");
    }
    if head.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        return Some("image/x-icon");
    }
    None
}

fn raster_mime_from_ext(ext: &str) -> Option<&'static str> {
    match ext {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "ico" => Some("image/x-icon"),
        "avif" => Some("image/avif"),
        _ => None,
    }
}

fn is_known_binary_ext(ext: &str) -> bool {
    matches!(
        ext,
        "exe"
            | "dll"
            | "so"
            | "dylib"
            | "bin"
            | "o"
            | "obj"
            | "a"
            | "lib"
            | "class"
            | "wasm"
            | "pdf"
            | "zip"
            | "gz"
            | "gzip"
            | "tar"
            | "tgz"
            | "bz2"
            | "xz"
            | "7z"
            | "rar"
            | "zst"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "mp3"
            | "mp4"
            | "m4a"
            | "mov"
            | "avi"
            | "mkv"
            | "wav"
            | "flac"
            | "ogg"
            | "webm"
            | "woff"
            | "woff2"
            | "ttf"
            | "otf"
            | "eot"
            | "sqlite"
            | "db"
            | "pyc"
            | "pyo"
            | "jar"
            | "war"
            | "apk"
            | "ipa"
            | "dmg"
            | "iso"
            | "deb"
            | "rpm"
            | "pb"
            | "parquet"
    )
}

fn is_known_text_ext(ext: &str) -> bool {
    matches!(
        ext,
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "kt"
            | "kts"
            | "swift"
            | "py"
            | "pyi"
            | "go"
            | "java"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "cxx"
            | "hh"
            | "hpp"
            | "hxx"
            | "cs"
            | "m"
            | "mm"
            | "rb"
            | "php"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "nu"
            | "ps1"
            | "psm1"
            | "bat"
            | "cmd"
            | "json"
            | "jsonc"
            | "jsonl"
            | "ndjson"
            | "toml"
            | "yaml"
            | "yml"
            | "xml"
            | "css"
            | "scss"
            | "sass"
            | "less"
            | "sql"
            | "txt"
            | "log"
            | "diff"
            | "patch"
            | "env"
            | "ini"
            | "cfg"
            | "conf"
            | "csv"
            | "tsv"
            | "lua"
            | "pl"
            | "r"
            | "scala"
            | "clj"
            | "ex"
            | "exs"
            | "erl"
            | "hs"
            | "ml"
            | "zig"
            | "nim"
            | "dart"
            | "groovy"
            | "gradle"
            | "vue"
            | "svelte"
            | "astro"
            | "graphql"
            | "gql"
            | "proto"
            | "tf"
            | "tfvars"
            | "hcl"
            | "nix"
            | "mk"
            | "cmake"
            | "rst"
            | "adoc"
            | "tex"
            | "bib"
            | "properties"
            | "lock"
            | "sum"
            | "mod"
            | "gitignore"
            | "gitattributes"
            | "editorconfig"
    )
}

fn is_known_text_filename(name: &str) -> bool {
    matches!(
        name,
        "makefile"
            | "gnumakefile"
            | "dockerfile"
            | "containerfile"
            | "justfile"
            | "jenkinsfile"
            | "vagrantfile"
            | "procfile"
            | "gemfile"
            | "rakefile"
            | "brewfile"
            | "podfile"
            | "fastfile"
            | "readme"
            | "license"
            | "licence"
            | "changelog"
            | "changes"
            | "history"
            | "authors"
            | "contributors"
            | "notice"
            | "copying"
            | "todo"
            | ".gitignore"
            | ".gitattributes"
            | ".gitmodules"
            | ".dockerignore"
            | ".editorconfig"
            | ".env"
            | ".bashrc"
            | ".bash_profile"
            | ".zshrc"
            | ".zprofile"
            | ".profile"
            | ".vimrc"
            | ".npmrc"
            | ".yarnrc"
            | ".prettierrc"
            | ".eslintrc"
    )
}

fn is_valid_utf8_prefix(sample: &[u8]) -> bool {
    match std::str::from_utf8(sample) {
        Ok(_) => true,
        // 截断到 8 KiB 的多字节 UTF-8 字符末尾可能不完整；只要前面无非法字节即视为合法前缀。
        Err(err) => err.error_len().is_none() && sample.len() == MAX_HEAD_BYTES,
    }
}

/// 根据路径扩展名与文件头（最多检查前 8 KiB）判定文件分类与权威 MIME。
pub fn classify_file(path: &Path, head: &[u8]) -> FileClassification {
    let sample = &head[..head.len().min(MAX_HEAD_BYTES)];
    let has_nul = sample.contains(&0);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_ascii_lowercase);

    if let Some(ext) = ext.as_deref() {
        if ext == "svg" {
            if has_nul {
                return BINARY_CLASSIFICATION;
            }
            return FileClassification {
                kind: FileKind::Image,
                mime: "image/svg+xml",
                is_svg: true,
            };
        }

        if let Some(ext_mime) = raster_mime_from_ext(ext) {
            let mime = detect_raster_image_magic(sample).unwrap_or(ext_mime);
            return FileClassification {
                kind: FileKind::Image,
                mime,
                is_svg: false,
            };
        }

        if matches!(ext, "md" | "markdown" | "mdx") {
            if has_nul {
                return BINARY_CLASSIFICATION;
            }
            return FileClassification {
                kind: FileKind::Markdown,
                mime: "text/markdown; charset=utf-8",
                is_svg: false,
            };
        }

        if matches!(ext, "html" | "htm" | "xhtml") {
            if has_nul {
                return BINARY_CLASSIFICATION;
            }
            return FileClassification {
                kind: FileKind::Html,
                mime: "text/html; charset=utf-8",
                is_svg: false,
            };
        }

        if is_known_binary_ext(ext) {
            return BINARY_CLASSIFICATION;
        }

        if is_known_text_ext(ext) {
            if has_nul {
                return BINARY_CLASSIFICATION;
            }
            return TEXT_CLASSIFICATION;
        }
    }

    if let Some(name) = file_name.as_deref()
        && is_known_text_filename(name)
    {
        if has_nul {
            return BINARY_CLASSIFICATION;
        }
        return TEXT_CLASSIFICATION;
    }

    if let Some(mime) = detect_strong_image_magic(sample) {
        return FileClassification {
            kind: FileKind::Image,
            mime,
            is_svg: false,
        };
    }

    if !has_nul && is_valid_utf8_prefix(sample) {
        return TEXT_CLASSIFICATION;
    }

    BINARY_CLASSIFICATION
}

/// 为 `/preview/{ticket}/*` 静态资源响应推导 `Content-Type`。
pub fn mime_for_preview_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if let Some(ext) = ext.as_deref() {
        let explicit = match ext {
            "html" | "htm" | "xhtml" => Some("text/html; charset=utf-8"),
            "css" => Some("text/css; charset=utf-8"),
            "js" | "mjs" | "cjs" => Some("text/javascript; charset=utf-8"),
            "json" | "map" => Some("application/json; charset=utf-8"),
            "svg" => Some("image/svg+xml"),
            "png" => Some("image/png"),
            "jpg" | "jpeg" => Some("image/jpeg"),
            "gif" => Some("image/gif"),
            "webp" => Some("image/webp"),
            "bmp" => Some("image/bmp"),
            "ico" => Some("image/x-icon"),
            "avif" => Some("image/avif"),
            "woff" => Some("font/woff"),
            "woff2" => Some("font/woff2"),
            "ttf" => Some("font/ttf"),
            "otf" => Some("font/otf"),
            "wasm" => Some("application/wasm"),
            "txt" => Some("text/plain; charset=utf-8"),
            "csv" => Some("text/csv; charset=utf-8"),
            "md" | "markdown" | "mdx" => Some("text/markdown; charset=utf-8"),
            "xml" => Some("application/xml; charset=utf-8"),
            _ => None,
        };
        if let Some(mime) = explicit {
            return mime;
        }
    }
    mime_guess::from_path(path)
        .first_raw()
        .unwrap_or("application/octet-stream")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn classifies_images_svg_markdown_html_text_and_binary() {
        let png = classify_file(Path::new("a.png"), b"\x89PNG\r\n\x1a\n");
        assert_eq!(png.kind, FileKind::Image);
        assert_eq!(png.mime, "image/png");
        assert!(!png.is_svg);

        // Magic bytes override mismatched raster extension.
        let disguised = classify_file(Path::new("shot.png"), b"\xFF\xD8\xFF\xE0\x00\x10JFIF");
        assert_eq!(disguised.kind, FileKind::Image);
        assert_eq!(disguised.mime, "image/jpeg");
        assert!(!disguised.is_svg);

        let webp = classify_file(Path::new("pic.webp"), b"RIFF\x24\x00\x00\x00WEBPVP8 ");
        assert_eq!(webp.kind, FileKind::Image);
        assert_eq!(webp.mime, "image/webp");

        let avif = classify_file(
            Path::new("pic.avif"),
            b"\x00\x00\x00\x1cftypavif\x00\x00\x00\x00avifmif1",
        );
        assert_eq!(avif.kind, FileKind::Image);
        assert_eq!(avif.mime, "image/avif");

        let avif_compat = classify_file(
            Path::new("compat_img"),
            b"\x00\x00\x00\x18ftypmif1\x00\x00\x00\x00mif1avif",
        );
        assert_eq!(avif_compat.kind, FileKind::Image);
        assert_eq!(avif_compat.mime, "image/avif");

        let svg = classify_file(Path::new("chart.svg"), b"<svg></svg>");
        assert_eq!(svg.kind, FileKind::Image);
        assert!(svg.is_svg);
        assert_eq!(svg.mime, "image/svg+xml");

        // SVG containing NUL bytes is treated as binary.
        assert_eq!(
            classify_file(Path::new("bad.svg"), b"<svg>\0</svg>").kind,
            FileKind::Binary
        );

        let md = classify_file(Path::new("README.md"), b"# hi");
        assert_eq!(md.kind, FileKind::Markdown);
        assert_eq!(md.mime, "text/markdown; charset=utf-8");
        assert!(!md.is_svg);

        // Markdown with NUL bytes is treated as binary.
        assert_eq!(
            classify_file(Path::new("corrupt.md"), b"# hi\0binary").kind,
            FileKind::Binary
        );

        let html = classify_file(Path::new("report.html"), b"<!doctype html>");
        assert_eq!(html.kind, FileKind::Html);
        assert_eq!(html.mime, "text/html; charset=utf-8");

        let mk = classify_file(Path::new("Makefile"), b"all:\n\techo hi\n");
        assert_eq!(mk.kind, FileKind::Text);
        assert_eq!(mk.mime, "text/plain; charset=utf-8");

        // Text starting with "BM" must NOT false-positive as BMP.
        assert_eq!(
            classify_file(Path::new("notes.txt"), b"BM = benchmark").kind,
            FileKind::Text
        );

        // Unknown extension with valid UTF-8 CJK truncated mid-character at 8 KiB boundary.
        let mut cjk_8k = Vec::with_capacity(8192);
        while cjk_8k.len() + 3 <= 8192 {
            cjk_8k.extend_from_slice("中".as_bytes());
        }
        let remaining = 8192 - cjk_8k.len();
        cjk_8k.extend_from_slice(&"中".as_bytes()[..remaining]);
        assert_eq!(cjk_8k.len(), 8192);
        assert_eq!(
            classify_file(Path::new("README_CUSTOM"), &cjk_8k).kind,
            FileKind::Text
        );

        // Known binary formats (even with ASCII header) and NUL-containing blobs -> Binary.
        let pdf = classify_file(Path::new("doc.pdf"), b"%PDF-1.7\n1 0 obj\n");
        assert_eq!(pdf.kind, FileKind::Binary);
        assert_eq!(pdf.mime, "application/octet-stream");

        let bin = classify_file(Path::new("blob.bin"), b"\x00\x01\x02\x03");
        assert_eq!(bin.kind, FileKind::Binary);
        assert_eq!(bin.mime, "application/octet-stream");

        // Extensionless invalid UTF-8 without NUL -> Binary.
        assert_eq!(
            classify_file(Path::new("unknown"), b"\xFF\xFE\xFD\xFC").kind,
            FileKind::Binary
        );
    }

    #[test]
    fn file_kind_serializes_as_kebab_case() {
        assert_eq!(serde_json::to_string(&FileKind::Image).unwrap(), "\"image\"");
        assert_eq!(
            serde_json::to_string(&FileKind::Markdown).unwrap(),
            "\"markdown\""
        );
        assert_eq!(serde_json::to_string(&FileKind::Html).unwrap(), "\"html\"");
        assert_eq!(serde_json::to_string(&FileKind::Text).unwrap(), "\"text\"");
        assert_eq!(
            serde_json::to_string(&FileKind::Binary).unwrap(),
            "\"binary\""
        );
    }

    #[test]
    fn mime_for_preview_path_covers_web_assets_and_mime_guess_fallback() {
        let cases = [
            ("index.html", "text/html; charset=utf-8"),
            ("INDEX.HTM", "text/html; charset=utf-8"),
            ("style.css", "text/css; charset=utf-8"),
            ("app.js", "text/javascript; charset=utf-8"),
            ("mod.mjs", "text/javascript; charset=utf-8"),
            ("data.json", "application/json; charset=utf-8"),
            ("icon.svg", "image/svg+xml"),
            ("shot.png", "image/png"),
            ("photo.jpg", "image/jpeg"),
            ("photo.jpeg", "image/jpeg"),
            ("anim.gif", "image/gif"),
            ("pic.webp", "image/webp"),
            ("pic.bmp", "image/bmp"),
            ("favicon.ico", "image/x-icon"),
            ("hero.avif", "image/avif"),
            ("font.woff", "font/woff"),
            ("font.woff2", "font/woff2"),
            ("font.ttf", "font/ttf"),
            ("core.wasm", "application/wasm"),
            ("readme.txt", "text/plain; charset=utf-8"),
            ("doc.md", "text/markdown; charset=utf-8"),
        ];
        for (name, expected) in cases {
            assert_eq!(
                mime_for_preview_path(Path::new(name)),
                expected,
                "unexpected preview MIME for {name}"
            );
        }

        // mime_guess fallback for non-hardcoded standard extensions
        assert_eq!(mime_for_preview_path(Path::new("clip.mp4")), "video/mp4");
        assert_eq!(
            mime_for_preview_path(Path::new("report.pdf")),
            "application/pdf"
        );
        // Unknown extension falls back to application/octet-stream
        assert_eq!(
            mime_for_preview_path(Path::new("blob.unknownext98765")),
            "application/octet-stream"
        );
    }
}
