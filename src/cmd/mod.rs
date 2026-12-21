//! Subcommand implementations. Each takes a `Ctx` (paths, config, rules, index).

pub mod act;
pub mod digest;
pub mod review;
pub mod setup;
pub mod sync;

use crate::config::Config;
use crate::paths::Paths;
use crate::rules::{Engine, RulesFile};
use crate::store::{Row, Store};
use anyhow::Result;

pub struct Ctx {
    pub paths: Paths,
    pub config: Config,
    pub rules: RulesFile,
    pub store: Store,
}

impl Ctx {
    pub fn load() -> Result<Self> {
        let paths = Paths::resolve()?;
        paths.ensure()?;
        Ok(Ctx {
            config: Config::load(&paths.config_file())?,
            rules: RulesFile::load(&paths.rules_file())?,
            store: Store::open(&paths.index_db())?,
            paths,
        })
    }

    /// Re-run the rules over every message whose decision isn't pinned. Returns rows touched.
    pub fn classify(&self) -> Result<usize> {
        let engine = Engine::new(&self.rules)?;
        let mut n = 0;
        for row in self.store.rows()? {
            if row.source == "manual" { continue; }
            let d = engine.classify(&row.msg);
            if row.decision.as_ref() != Some(&d) {
                self.store.set_decision(&row.msg.key(), &d, "rules")?;
                n += 1;
            }
        }
        Ok(n)
    }

    pub fn rows_for(&self, account: Option<&str>) -> Result<Vec<Row>> {
        Ok(self.store.rows()?.into_iter().filter(|r| account.is_none_or(|a| r.msg.account == a)).collect())
    }
}

pub fn now() -> i64 { chrono::Utc::now().timestamp() }

pub fn when(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|d| d.with_timezone(&chrono::Local).format("%a %b %e %H:%M").to_string())
        .unwrap_or_default()
}

pub fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n - 1).collect::<String>() + "…" }
}
