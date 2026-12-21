//! `digest`: the read list. `read = "now"` first, then `later`, then mail no rule knows yet.

use super::{clip, now, when, Ctx};
use crate::rules::Read;
use crate::store::Row;
use anyhow::Result;

pub fn run(ctx: &Ctx, account: Option<&str>, hours: Option<i64>, mark: bool, json: bool) -> Result<()> {
    let since = match hours {
        Some(h) => now() - h * 3600,
        None => match ctx.store.get("last_digest")? {
            Some(t) => t.parse()?,
            None => now() - ctx.config.digest.since_hours * 3600,
        },
    };
    let rows: Vec<Row> = ctx.rows_for(account)?.into_iter()
        .filter(|r| r.msg.date >= since && r.decision.as_ref().is_some_and(|d| d.read != Read::Skip))
        .collect();
    let bucket = |want: &str| -> Vec<&Row> {
        rows.iter().filter(|r| {
            let d = r.decision.as_ref().unwrap();
            match want {
                "unknown" => d.is_unknown() && r.source != "manual",
                w => !(d.is_unknown() && r.source != "manual") && d.read.as_str() == w,
            }
        }).collect()
    };
    let sections = [("Read now", bucket("now")), ("Later", bucket("later")), ("Not sorted yet", bucket("unknown"))];

    if json {
        let out: serde_json::Value = sections.iter().map(|(title, rs)| {
            (title.to_string(), serde_json::Value::Array(rs.iter().map(|r| serde_json::json!({
                "key": r.msg.key(), "account": r.msg.account, "from": r.msg.from, "from_name": r.msg.from_name,
                "subject": r.msg.subject, "date": r.msg.date, "unread": !r.msg.seen,
                "tags": r.decision.as_ref().map(|d| d.tags.clone()),
            })).collect()))
        }).collect::<serde_json::Map<_, _>>().into();
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("Read list since {}", when(since));
        for (title, rs) in &sections {
            if rs.is_empty() { continue; }
            println!("\n{title} ({})", rs.len());
            for r in rs {
                let who = if r.msg.from_name.is_empty() { &r.msg.from } else { &r.msg.from_name };
                println!("  {} {:<10} {:<24} {}", if r.msg.seen { " " } else { "•" }, r.msg.account, clip(who, 24), clip(&r.msg.subject, 70));
            }
        }
        if rows.is_empty() { println!("\nNothing new to read."); }
    }
    if mark { ctx.store.put("last_digest", &now().to_string())?; }
    Ok(())
}
