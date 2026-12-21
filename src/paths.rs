//! Where mailclerk keeps its state. Nothing lives in the repo or the working directory.
//!
//! Default (XDG on Linux, the platform equivalents elsewhere):
//!   config: ~/.config/mailclerk/{config.toml, rules.toml}
//!   data:   ~/.local/share/mailclerk/{index.db, tokens/, rules-history/}
//! `MAILCLERK_HOME=<dir>` puts both under one directory (handy for tests and portable setups).

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
}

impl Paths {
    pub fn resolve() -> Result<Self> {
        if let Some(home) = std::env::var_os("MAILCLERK_HOME") {
            let home = PathBuf::from(home);
            return Ok(Self { config_dir: home.join("config"), data_dir: home.join("data") });
        }
        let dirs = directories::ProjectDirs::from("", "", "mailclerk")
            .context("could not determine a home directory; set MAILCLERK_HOME")?;
        Ok(Self { config_dir: dirs.config_dir().into(), data_dir: dirs.data_dir().into() })
    }

    pub fn config_file(&self) -> PathBuf { self.config_dir.join("config.toml") }
    pub fn rules_file(&self) -> PathBuf { self.config_dir.join("rules.toml") }
    pub fn index_db(&self) -> PathBuf { self.data_dir.join("index.db") }
    pub fn tokens_dir(&self) -> PathBuf { self.data_dir.join("tokens") }
    pub fn rules_history(&self) -> PathBuf { self.data_dir.join("rules-history") }

    pub fn ensure(&self) -> Result<()> {
        for d in [&self.config_dir, &self.data_dir, &self.tokens_dir(), &self.rules_history()] {
            std::fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
        }
        private(&self.tokens_dir())
    }
}

/// Restrict a file or directory to the current user (no-op off Unix).
pub fn private(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if path.is_dir() { 0o700 } else { 0o600 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    let _ = path;
    Ok(())
}

/// Write a file atomically with user-only permissions.
pub fn write_private(path: &Path, contents: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, contents)?;
    private(&tmp)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}
