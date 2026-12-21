//! `sync`: read-only header fetch into the index, then classify.

use super::{now, Ctx};
use crate::backend;
use anyhow::Result;

pub fn run(ctx: &Ctx, account: Option<&str>) -> Result<()> {
    for acct in ctx.config.select(account)? {
        let since = now() - acct.initial_days * 86_400;
        let res = (|| -> Result<usize> {
            let mut be = backend::open(acct, &ctx.paths)?;
            let mut new = 0;
            for folder in &acct.folders {
                let cursor = ctx.store.cursor(&acct.name, folder)?;
                let got = be.fetch(folder, cursor, since)?;
                for m in &got.messages {
                    if ctx.store.upsert(m, now())? { new += 1; }
                }
                ctx.store.set_cursor(&acct.name, folder, got.cursor)?;
            }
            be.close();
            Ok(new)
        })();
        match res {
            Ok(n) => println!("{:<12} {n} new", acct.name),
            Err(e) => eprintln!("{:<12} error: {e:#}", acct.name),
        }
    }
    ctx.store.put("last_sync", &now().to_string())?;
    let changed = ctx.classify()?;
    println!("classified {changed} message(s)");
    Ok(())
}

/// `classify`: re-run rules over the index (after editing rules.toml by hand).
pub fn classify(ctx: &Ctx) -> Result<()> {
    let n = ctx.classify()?;
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for r in ctx.store.rows()? {
        let name = r.decision.and_then(|d| d.rules.first().cloned()).unwrap_or_else(|| "(unknown)".into());
        *counts.entry(name).or_default() += 1;
    }
    println!("{n} decision(s) changed");
    for (rule, c) in counts { println!("{c:>6}  {rule}"); }
    Ok(())
}
