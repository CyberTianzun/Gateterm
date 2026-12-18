//! Reads and updates `gateterm`'s shared `config.toml` (preserving user comments via `toml_edit`),
//! aligned with `clients/desktop-web/src/configfile.rs`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use gateterm_server::config::Config as ServerConfig;
use toml_edit::{DocumentMut, value};

use crate::i18n::LanguagePref;

#[derive(Debug, Clone)]
pub struct ServerConfigSummary {
    pub window_size: String,
    pub web_title: Option<String>,
    pub launchers: Vec<(String, String)>,
    pub config_error: Option<String>,
}

impl Default for ServerConfigSummary {
    fn default() -> Self {
        Self {
            window_size: "smallest".to_string(),
            web_title: None,
            launchers: Vec::new(),
            config_error: None,
        }
    }
}

pub fn default_path() -> Result<PathBuf> {
    let dirs =
        directories::ProjectDirs::from("", "", "gateterm").context("Cannot locate config dir")?;
    Ok(dirs.config_dir().join("config.toml"))
}

pub fn load_server_summary() -> ServerConfigSummary {
    load_server_summary_from(None)
}

pub fn load_server_summary_from(path: Option<&Path>) -> ServerConfigSummary {
    match ServerConfig::load(path.map(Path::to_path_buf)) {
        Ok(cfg) => ServerConfigSummary {
            window_size: format!("{:?}", cfg.window_size).to_lowercase(),
            web_title: gateterm_server::config::normalize_web_title(cfg.web_title),
            launchers: cfg
                .launchers
                .iter()
                .map(|l| (l.name.clone(), l.command.join(" ")))
                .collect(),
            config_error: None,
        },
        Err(e) => ServerConfigSummary {
            window_size: "smallest".to_string(),
            web_title: None,
            launchers: Vec::new(),
            config_error: Some(format!("{e:#}")),
        },
    }
}

pub fn save_shared_server_config(
    path: &Path,
    listen: SocketAddr,
    token: Option<&str>,
    web_title: Option<&str>,
    language: LanguagePref,
) -> Result<()> {
    let existing = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("Could not read {}", path.display())),
    };
    let mut doc: DocumentMut = existing
        .parse()
        .with_context(|| format!("Failed to parse {}", path.display()))?;

    doc["listen"] = value(listen.to_string());
    match token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => doc["token"] = value(t),
        None => {
            doc.remove("token");
        }
    }
    match gateterm_server::config::normalize_web_title(web_title.map(str::to_string)) {
        Some(t) => doc["web_title"] = value(t),
        None => {
            doc.remove("web_title");
        }
    }

    let lang_code = match language {
        LanguagePref::Auto => "auto",
        LanguagePref::ZhCn => "zh-CN",
        LanguagePref::En => "en",
    };
    let desktop = doc
        .entry("desktop")
        .or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
    let desktop = desktop
        .as_table_like_mut()
        .context("[desktop] must be a table")?;
    desktop.insert("language", value(lang_code));

    write_atomic(path, doc.to_string().as_bytes())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("Failed to create directory {}", dir.display()))?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, bytes).with_context(|| format!("Failed to write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("Failed to replace {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_shared_server_config_writes_and_clears_web_title_preserving_comments_and_desktop_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# keep user comment\n[[launcher]]\nname = \"Custom\"\ncommand = [\"sh\"]\n\n[desktop]\nhooks_prompted = true\nweb_host = \"192.168.1.9\"\n",
        )
        .unwrap();

        let addr: SocketAddr = "127.0.0.1:17683".parse().unwrap();
        save_shared_server_config(
            &path,
            addr,
            Some("secret-token"),
            Some("  Studio\nWorkstation  "),
            LanguagePref::ZhCn,
        )
        .unwrap();

        let summary = load_server_summary_from(Some(&path));
        assert_eq!(summary.web_title.as_deref(), Some("Studio Workstation"));
        assert_eq!(summary.launchers.len(), 1);
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("# keep user comment"));
        assert!(raw.contains("hooks_prompted = true"));
        assert!(raw.contains("web_host = \"192.168.1.9\""));

        save_shared_server_config(&path, addr, Some("secret-token"), Some("   "), LanguagePref::En)
            .unwrap();
        let cleared = load_server_summary_from(Some(&path));
        assert_eq!(cleared.web_title, None);
        let raw_after = std::fs::read_to_string(&path).unwrap();
        assert!(!raw_after.contains("web_title"));
        assert!(raw_after.contains("hooks_prompted = true"));
    }
}
