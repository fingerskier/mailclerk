//! `sort` and `cleanup`: the only commands that change mailboxes. Both are dry runs unless
//! `--apply` is given. Ops are recorded once done and never repeated. Nothing is ever expunged
//! by cleanup; it moves to the account's trash folder.

use super::{clip, now, Ctx};
use crate::backend::{self, Op};
use crate::config::{Account, TagMode};
use crate::rules::Dest;
use crate::store::Row;
use anyhow::Result;
use std::collections::BTreeMap;

/// Ops this row's decision still needs, in order (tags and flags before the move).
pub fn pending(ctx: &Ctx, row: &Row) -> Vec<Op> {
    let (Some(d), Ok(acct)) = (&row.decision, ctx.config.account(&row.msg.account)) else { return vec![] };
    let mut ops = Vec::new();
    if acct.tags != TagMode::Local && !d.tags.is_empty() {
        ops.push(Op::Tag(d.tags.iter().cloned().collect()));
    }
    if d.mark_read && !row.msg.seen { ops.push(Op::MarkRead); }
    if let Some(dest) = d.dest.as_ref().map(|x| folder(acct, x)) {
        if dest != row.msg.folder { ops.push(Op::Move(dest)); }
    }
    ops.retain(|o| !row.applied.contains(&o.id()));
    ops
}

fn folder(acct: &Account, d: &Dest) -> String {
    match d { Dest::Archive => acct.archive.clone(), Dest::Folder(f) => f.clone() }
}

pub fn sort(ctx: &Ctx, account: Option<&str>, apply: bool) -> Result<()> {
    let work: Vec<(Row, Vec<Op>)> = ctx.rows_for(account)?.into_iter()
        .map(|r| { let ops = pending(ctx, &r); (r, ops) })
        .filter(|(_, ops)| !ops.is_empty())
        .collect();
    if work.is_empty() { println!("Nothing to sort."); return Ok(()); }
    execute(ctx, work, apply)
}

pub fn cleanup_candidates(ctx: &Ctx, account: Option<&str>) -> Result<Vec<(Row, Vec<Op>)>> {
    let t = now();
    Ok(ctx.rows_for(account)?.into_iter().filter_map(|r| {
        let days = r.decision.as_ref()?.cleanup_after_days?;
        let acct = ctx.config.account(&r.msg.account).ok()?;
        let op = Op::Move(acct.trash.clone());
        let due = r.msg.date > 0 && r.msg.date < t - days as i64 * 86_400;
        (due && r.msg.folder != acct.trash && !r.applied.contains(&op.id())).then(|| (r, vec![op]))
    }).collect())
}

pub fn cleanup(ctx: &Ctx, account: Option<&str>, apply: bool) -> Result<()> {
    let work = cleanup_candidates(ctx, account)?;
    if work.is_empty() { println!("No cleanup due."); return Ok(()); }
    let mut by_rule: BTreeMap<String, Vec<&Row>> = BTreeMap::new();
    for (r, _) in &work {
        let rule = r.decision.as_ref().and_then(|d| d.rules.first().cloned()).unwrap_or_default();
        by_rule.entry(rule).or_default().push(r);
    }
    println!("Weekly cleanup: {} message(s) to move to trash", work.len());
    for (rule, rows) in &by_rule {
        let days = rows[0].decision.as_ref().and_then(|d| d.cleanup_after_days).unwrap_or(0);
        println!("\n  {rule} ({} message(s), older than {days} days)", rows.len());
        for r in rows.iter().take(5) {
            println!("    {:<10} {:<28} {}", r.msg.account, clip(&r.msg.from, 28), clip(&r.msg.subject, 60));
        }
        if rows.len() > 5 { println!("    … and {} more", rows.len() - 5); }
    }
    println!();
    execute(ctx, work, apply)
}

fn execute(ctx: &Ctx, work: Vec<(Row, Vec<Op>)>, apply: bool) -> Result<()> {
    let mut by_acct: BTreeMap<String, Vec<(Row, Vec<Op>)>> = BTreeMap::new();
    for w in work { by_acct.entry(w.0.msg.account.clone()).or_default().push(w); }

    for (name, items) in by_acct {
        let acct = ctx.config.account(&name)?;
        if !apply {
            for (r, ops) in &items {
                let ops: Vec<_> = ops.iter().map(Op::id).collect();
                println!("[dry-run] {name:<10} {:<34} {:<44} {}", ops.join(" "), clip(&r.msg.subject, 44), clip(&r.msg.from, 30));
            }
            continue;
        }
        let mut be = match backend::open(acct, &ctx.paths) {
            Ok(b) => b,
            Err(e) => { eprintln!("{name}: {e:#}"); continue; }
        };
        let (mut ok, mut failed) = (0, 0);
        for (mut r, ops) in items {
            for op in ops {
                match be.apply(&r.msg, &op, acct.tags) {
                    Ok(moved) => {
                        ctx.store.mark_applied(&r.msg.key(), &op.id())?;
                        if let (Op::Move(dest), Some(loc)) = (&op, moved) {
                            ctx.store.relocate(&r.msg.key(), dest, &loc)?;
                            r.msg.folder = dest.clone();
                            r.msg.loc = loc;
                        }
                        ok += 1;
                    }
                    Err(e) => {
                        failed += 1;
                        eprintln!("{name}: {} on {:?}: {e:#}", op.id(), clip(&r.msg.subject, 50));
                        break; // don't move a message whose earlier op failed
                    }
                }
            }
        }
        be.close();
        println!("{name:<12} applied {ok} op(s), {failed} failed");
    }
    if !apply { println!("\nDry run: nothing changed. Re-run with --apply to carry these out."); }
    Ok(())
}
