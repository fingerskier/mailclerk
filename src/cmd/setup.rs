//! `init`, `paths`, `accounts`, `login`, `status`.

use super::Ctx;
use crate::config::{self, Auth, Config, Source};
use crate::paths::Paths;
use crate::{oauth, rules};
use anyhow::Result;

pub fn init() -> Result<()> {
    let p = Paths::resolve()?;
    p.ensure()?;
    for (file, body) in [(p.config_file(), config::SAMPLE), (p.rules_file(), rules::SAMPLE)] {
        if file.exists() {
            println!("kept     {}", file.display());
        } else {
            std::fs::write(&file, body)?;
            println!("created  {}", file.display());
        }
    }
    println!("data     {}", p.data_dir.display());
    println!("\nNext: add accounts to config.toml, then `mailclerk sync`.");
    Ok(())
}

pub fn paths() -> Result<()> {
    let p = Paths::resolve()?;
    println!("config   {}", p.config_file().display());
    println!("rules    {}", p.rules_file().display());
    println!("index    {}", p.index_db().display());
    println!("tokens   {}", p.tokens_dir().display());
    println!("history  {}", p.rules_history().display());
    Ok(())
}

pub fn accounts() -> Result<()> {
    let p = Paths::resolve()?;
    let cfg = Config::load(&p.config_file())?;
    if cfg.accounts.is_empty() { println!("No accounts yet; edit {}", p.config_file().display()); }
    for a in &cfg.accounts {
        let (where_, auth) = match &a.source {
            Source::Local { path } => (path.display().to_string(), "files".to_string()),
            Source::Imap { host, port, username, auth, .. } => {
                let auth = match auth {
                    Auth::Password { .. } => "password".to_string(),
                    Auth::Oauth2 { provider, .. } => {
                        let has = p.tokens_dir().join(format!("{}.json", a.name)).exists();
                        format!("oauth2/{provider:?}{}", if has { "" } else { " (run `mailclerk login`)" }).to_lowercase()
                    }
                };
                (format!("{username} @ {host}:{port}"), auth)
            }
        };
        println!("{:<12} {:<40} {:<10} folders={} tags={:?}", a.name, where_, auth, a.folders.join(","), a.tags);
    }
    Ok(())
}

pub fn login(name: &str) -> Result<()> {
    let p = Paths::resolve()?;
    let cfg = Config::load(&p.config_file())?;
    oauth::login(cfg.account(name)?, &p)
}

pub fn status(ctx: &Ctx) -> Result<()> {
    let rows = ctx.store.rows()?;
    let unknown = rows.iter().filter(|r| r.decision.as_ref().is_some_and(|d| d.review) && r.source != "manual").count();
    let pending: usize = rows.iter().map(|r| super::act::pending(ctx, r).len()).sum();
    let cleanup = super::act::cleanup_candidates(ctx, None)?.len();
    println!("messages indexed   {}", rows.len());
    println!("review queue       {unknown}");
    println!("pending actions    {pending}   (`mailclerk sort`)");
    println!("cleanup candidates {cleanup}   (`mailclerk cleanup`)");
    println!("rules              {}", ctx.rules.rules.len());
    if let Some(t) = ctx.store.get("last_sync")? { println!("last sync          {}", super::when(t.parse()?)); }
    Ok(())
}
