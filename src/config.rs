//! `config.toml`: accounts and how to authenticate to them. Secrets are never stored here;
//! the config only says *how to obtain* them (a command, an env var, or an OAuth token cache).

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct Config {
    #[serde(default)]
    pub digest: DigestCfg,
    #[serde(default, rename = "account")]
    pub accounts: Vec<Account>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DigestCfg {
    /// Window used by `digest` when no earlier digest has been marked.
    #[serde(default = "d_since_hours")]
    pub since_hours: i64,
}
impl Default for DigestCfg {
    fn default() -> Self { Self { since_hours: d_since_hours() } }
}
fn d_since_hours() -> i64 { 12 }

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Account {
    pub name: String,
    #[serde(flatten)]
    pub source: Source,
    /// Folders to scan. Default: INBOX.
    #[serde(default = "d_folders")]
    pub folders: Vec<String>,
    /// Destination for `archive = true` rules.
    #[serde(default = "d_archive")]
    pub archive: String,
    /// Destination for weekly cleanup. mailclerk never expunges; it moves to trash.
    #[serde(default = "d_trash")]
    pub trash: String,
    /// How tags are written back to the server.
    #[serde(default)]
    pub tags: TagMode,
    /// On first sync, only look this far back.
    #[serde(default = "d_initial_days")]
    pub initial_days: i64,
}
fn d_folders() -> Vec<String> { vec!["INBOX".into()] }
fn d_archive() -> String { "Archive".into() }
fn d_trash() -> String { "Trash".into() }
fn d_initial_days() -> i64 { 30 }

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Source {
    Imap {
        host: String,
        #[serde(default = "d_port")]
        port: u16,
        username: String,
        auth: Auth,
        /// `tls` (default, port 993), `starttls` (port 143), or `plain` (localhost only, e.g. a bridge).
        #[serde(default)]
        security: Security,
    },
    /// A directory of `.eml` files, one sub-directory per folder. Used for offline testing
    /// and demos; moves are file renames.
    Local { path: PathBuf },
}
fn d_port() -> u16 { 993 }

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "method", rename_all = "lowercase")]
pub enum Auth {
    /// Plain IMAP LOGIN. Fine for Purelymail and for Gmail with an app password.
    Password {
        /// Shell command printing the password, e.g. `pass show mail/purelymail`.
        password_cmd: Option<String>,
        /// Or: name of an environment variable holding it.
        password_env: Option<String>,
    },
    /// SASL XOAUTH2 with a refresh token cached by `mailclerk login`.
    Oauth2 {
        provider: Provider,
        client_id: String,
        /// Google "installed app" clients have a (non-secret) secret; Microsoft public clients don't.
        client_secret_cmd: Option<String>,
        /// Microsoft only: `common`, `organizations`, or a tenant id.
        #[serde(default = "d_tenant")]
        tenant: String,
    },
}
fn d_tenant() -> String { "common".into() }

#[derive(Debug, Clone, Copy, Deserialize, Serialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Security {
    #[default]
    Tls,
    Starttls,
    Plain,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Provider { Google, Microsoft }

#[derive(Debug, Clone, Copy, Deserialize, Serialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TagMode {
    /// Tags live only in mailclerk's index.
    #[default]
    Local,
    /// IMAP keywords (`STORE +FLAGS (mc-tag)`); works where the server allows custom keywords.
    Keyword,
    /// Gmail labels via `X-GM-LABELS`, nested under `mailclerk/`.
    Gmail,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading {} (run `mailclerk init` first)", path.display()))?;
        let cfg: Self = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<()> {
        let mut seen = std::collections::HashSet::new();
        for a in &self.accounts {
            if !seen.insert(&a.name) {
                bail!("duplicate account name `{}`", a.name);
            }
            if let Source::Imap { host, security: Security::Plain, .. } = &a.source {
                if !["localhost", "127.0.0.1", "::1"].contains(&host.as_str()) {
                    bail!("account `{}`: security = \"plain\" is only allowed for localhost", a.name);
                }
            }
        }
        Ok(())
    }

    pub fn account(&self, name: &str) -> Result<&Account> {
        self.accounts.iter().find(|a| a.name == name)
            .with_context(|| format!("no account named `{name}`"))
    }

    /// Accounts selected by an optional `--account` filter.
    pub fn select(&self, only: Option<&str>) -> Result<Vec<&Account>> {
        match only {
            Some(n) => Ok(vec![self.account(n)?]),
            None => Ok(self.accounts.iter().collect()),
        }
    }
}

pub const SAMPLE: &str = r#"# mailclerk accounts. Secrets are never written here: each account says how to fetch one.
# Docs: https://github.com/fingerskier/mailclerk#accounts

[digest]
since_hours = 12

# Gmail with an app password (simplest; needs 2-step verification on the Google account).
# [[account]]
# name = "gmail"
# kind = "imap"
# host = "imap.gmail.com"
# username = "you@gmail.com"
# archive = "[Gmail]/All Mail"
# trash = "[Gmail]/Trash"
# tags = "gmail"
# auth = { method = "password", password_cmd = "pass show mail/gmail-app" }

# Gmail with OAuth (bring your own Google Cloud "Desktop app" client), then `mailclerk login gmail2`.
# [[account]]
# name = "gmail2"
# kind = "imap"
# host = "imap.gmail.com"
# username = "you@gmail.com"
# tags = "gmail"
# auth = { method = "oauth2", provider = "google", client_id = "...apps.googleusercontent.com", client_secret_cmd = "pass show mail/google-client-secret" }

# Purelymail
# [[account]]
# name = "private"
# kind = "imap"
# host = "imap.purelymail.com"
# username = "you@yourdomain.com"
# tags = "keyword"
# auth = { method = "password", password_cmd = "pass show mail/purelymail" }

# Microsoft 365 (needs an Entra app registration with IMAP.AccessAsUser.All), then `mailclerk login work`.
# [[account]]
# name = "work"
# kind = "imap"
# host = "outlook.office365.com"
# username = "you@company.com"
# trash = "Deleted Items"
# auth = { method = "oauth2", provider = "microsoft", client_id = "<app id>", tenant = "organizations" }
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mixed_accounts() {
        let cfg: Config = toml::from_str(
            r#"
            [[account]]
            name = "p"
            kind = "imap"
            host = "imap.purelymail.com"
            username = "me@x.org"
            tags = "keyword"
            auth = { method = "password", password_env = "PM" }

            [[account]]
            name = "w"
            kind = "imap"
            host = "outlook.office365.com"
            username = "me@co.com"
            auth = { method = "oauth2", provider = "microsoft", client_id = "abc" }

            [[account]]
            name = "l"
            kind = "local"
            path = "/tmp/mail"
            "#,
        ).unwrap();
        assert_eq!(cfg.accounts.len(), 3);
        assert!(matches!(cfg.accounts[0].source, Source::Imap { port: 993, .. }));
        assert_eq!(cfg.accounts[0].tags, TagMode::Keyword);
        match &cfg.accounts[1].source {
            Source::Imap { auth: Auth::Oauth2 { tenant, provider, .. }, .. } => {
                assert_eq!(tenant, "common");
                assert_eq!(*provider, Provider::Microsoft);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(cfg.accounts[2].folders, vec!["INBOX"]);
    }

    #[test]
    fn plaintext_only_for_localhost() {
        let mk = |host: &str| toml::from_str::<Config>(&format!(
            "[[account]]\nname='a'\nkind='imap'\nhost='{host}'\nusername='u'\nsecurity='plain'\nauth={{method='password',password_env='X'}}"
        )).unwrap();
        assert!(mk("127.0.0.1").validate().is_ok());
        assert!(mk("imap.example.com").validate().is_err());
    }

    #[test]
    fn sample_parses() {
        let cfg: Config = toml::from_str(SAMPLE).unwrap();
        assert!(cfg.accounts.is_empty());
    }
}
