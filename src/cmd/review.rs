//! The AI tuning loop.
//!
//! 1. `mailclerk review` exports the queue (mail no rule matched, plus `review = true` matches)
//!    as JSON: headers only, never bodies.
//! 2. An assistant (or you) writes a proposal TOML: new/changed `[[rule]]`s, `remove = [...]`,
//!    and `[[decision]]` pins for one-off messages.
//! 3. `mailclerk rules apply proposal.toml` shows exactly what would change across the index;
//!    `--write` snapshots the old rules into rules-history/ and saves the new ones.

use super::{clip, Ctx};
use crate::paths;
use crate::rules::{Decision, Dest, Engine, Read, Rule, RulesFile};
use crate::store::Row;
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

const HOWTO: &str = "Propose a TOML file with any of: [[rule]] tables (same schema as rules.toml; \
a rule whose name already exists replaces it, new ones are inserted before `insert_before` or appended), \
remove = [\"rule-name\", ...], and [[decision]] tables { key, tags, read = now|later|skip, archive, move, \
mark_read, note } to pin a single message. Prefer general rules (sender domain, list_id, header) over pins. \
Then run `mailclerk rules apply <file>` to preview and `--write` to save.";

pub fn export(ctx: &Ctx, account: Option<&str>, limit: usize, out: Option<&Path>) -> Result<()> {
    let queue: Vec<Row> = ctx.rows_for(account)?.into_iter()
        .filter(|r| r.source != "manual" && r.decision.as_ref().is_some_and(|d| d.review))
        .take(limit)
        .collect();
    let items: Vec<_> = queue.iter().map(|r| {
        let m = &r.msg;
        let pick = |h: &str| m.headers.get(h).cloned();
        serde_json::json!({
            "key": m.key(),
            "account": m.account,
            "folder": m.folder,
            "from": m.from,
            "from_name": m.from_name,
            "to": m.to,
            "subject": m.subject,
            "date": m.date,
            "list_id": m.list_id,
            "list_unsubscribe": m.list_unsubscribe,
            "matched_rules": r.decision.as_ref().map(|d| d.rules.clone()).unwrap_or_default(),
            "headers": {
                "precedence": pick("precedence"),
                "auto-submitted": pick("auto-submitted"),
                "x-mailer": pick("x-mailer"),
                "reply-to": pick("reply-to"),
            },
        })
    }).collect();
    let doc = serde_json::json!({
        "howto": HOWTO,
        "rules_file": ctx.paths.rules_file(),
        "rules": ctx.rules.rules.iter().map(|r| &r.name).collect::<Vec<_>>(),
        "queue_size": items.len(),
        "items": items,
    });
    let text = serde_json::to_string_pretty(&doc)?;
    match out {
        Some(p) => { std::fs::write(p, text)?; eprintln!("wrote {} item(s) to {}", queue.len(), p.display()); }
        None => println!("{text}"),
    }
    Ok(())
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    #[serde(default, rename = "rule")]
    pub rules: Vec<Rule>,
    #[serde(default)]
    pub remove: Vec<String>,
    pub insert_before: Option<String>,
    #[serde(default, rename = "decision")]
    pub decisions: Vec<Pin>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    pub key: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub read: Option<Read>,
    #[serde(default)]
    pub archive: bool,
    #[serde(default, rename = "move")]
    pub move_to: Option<String>,
    #[serde(default)]
    pub mark_read: bool,
    /// For the human reading the proposal; not stored.
    #[serde(default)]
    #[allow(dead_code)]
    pub note: Option<String>,
}

impl Pin {
    fn decision(&self) -> Decision {
        Decision {
            rules: vec!["manual".into()],
            tags: self.tags.iter().cloned().collect(),
            read: self.read.unwrap_or_default(),
            dest: self.move_to.clone().map(Dest::Folder).or(self.archive.then_some(Dest::Archive)),
            mark_read: self.mark_read,
            cleanup_after_days: None,
            review: false,
        }
    }
}

pub struct Merged {
    pub rules: RulesFile,
    pub added: Vec<String>,
    pub replaced: Vec<String>,
    pub removed: Vec<String>,
}

/// Merge a proposal into a rules file and validate the result.
pub fn merge(base: &RulesFile, p: &Proposal) -> Result<Merged> {
    let mut out = base.clone();
    let (mut added, mut replaced, mut removed) = (vec![], vec![], vec![]);
    for name in &p.remove {
        let before = out.rules.len();
        out.rules.retain(|r| &r.name != name);
        if out.rules.len() == before { bail!("remove: no rule named `{name}`"); }
        removed.push(name.clone());
    }
    for rule in &p.rules {
        if let Some(slot) = out.rules.iter_mut().find(|r| r.name == rule.name) {
            *slot = rule.clone();
            replaced.push(rule.name.clone());
            continue;
        }
        match &p.insert_before {
            // Re-find the anchor each time so several new rules keep proposal order before it.
            Some(n) => {
                let at = out.rules.iter().position(|r| &r.name == n)
                    .with_context(|| format!("insert_before: no rule named `{n}`"))?;
                out.rules.insert(at, rule.clone());
            }
            None => out.rules.push(rule.clone()),
        }
        added.push(rule.name.clone());
    }
    Engine::new(&out).context("the merged rules are invalid")?;
    Ok(Merged { rules: out, added, replaced, removed })
}

pub fn apply(ctx: &Ctx, file: &Path, write: bool) -> Result<()> {
    let text = std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let proposal: Proposal = toml::from_str(&text).with_context(|| format!("parsing {}", file.display()))?;
    let Merged { rules: merged, added, replaced, removed } = merge(&ctx.rules, &proposal)?;
    let rows = ctx.store.rows()?;
    let keys: BTreeMap<String, &Row> = rows.iter().map(|r| (r.msg.key(), r)).collect();
    for pin in &proposal.decisions {
        if !keys.contains_key(&pin.key) { bail!("decision: no indexed message with key `{}`", pin.key); }
    }

    println!("Rules: +{} added, ~{} replaced, -{} removed", added.len(), replaced.len(), removed.len());
    for (sign, names) in [("+", &added), ("~", &replaced), ("-", &removed)] {
        for n in names { println!("  {sign} {n}"); }
    }

    // Simulate the new rules over the whole index.
    let engine = Engine::new(&merged)?;
    let pinned: BTreeMap<&str, &Pin> = proposal.decisions.iter().map(|p| (p.key.as_str(), p)).collect();
    let mut changes: BTreeMap<(String, String), Vec<&Row>> = BTreeMap::new();
    for r in &rows {
        if r.source == "manual" { continue; }
        let old = r.decision.as_ref().and_then(|d| d.rules.first().cloned()).unwrap_or_else(|| "(unknown)".into());
        let key = r.msg.key();
        let new = if pinned.contains_key(key.as_str()) { "manual".into() } else {
            engine.classify(&r.msg).rules.first().cloned().unwrap_or_else(|| "(unknown)".into())
        };
        if old != new { changes.entry((old, new)).or_default().push(r); }
    }
    let queue_before = rows.iter().filter(|r| r.source != "manual" && r.decision.as_ref().is_some_and(|d| d.review)).count();
    let queue_after = rows.iter().filter(|r| r.source != "manual" && !pinned.contains_key(r.msg.key().as_str())
        && engine.classify(&r.msg).review).count();

    if changes.is_empty() { println!("\nNo indexed message changes classification."); }
    for ((old, new), rs) in &changes {
        println!("\n  {old} -> {new}: {} message(s)", rs.len());
        for r in rs.iter().take(3) { println!("      {:<28} {}", clip(&r.msg.from, 28), clip(&r.msg.subject, 60)); }
    }
    println!("\nReview queue: {queue_before} -> {queue_after}");

    if !write {
        println!("\nDry run: nothing written. Re-run with --write to save.");
        return Ok(());
    }
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let backup = ctx.paths.rules_history().join(format!("rules-{stamp}.toml"));
    std::fs::copy(ctx.paths.rules_file(), &backup)?;
    paths::write_private(&ctx.paths.rules_file(), merged.to_toml()?.as_bytes())?;
    for pin in &proposal.decisions {
        ctx.store.set_decision(&pin.key, &pin.decision(), "manual")?;
    }
    Ctx::load()?.classify()?;
    println!("\nSaved {} (previous version: {})", ctx.paths.rules_file().display(), backup.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_replaces_inserts_and_removes() {
        let base = RulesFile::parse(crate::rules::SAMPLE).unwrap();
        let p: Proposal = toml::from_str(r#"
            insert_before = "newsletters"
            remove = ["people-i-know"]
            [[rule]]
            name = "github"
            from_domain = "github.com"
            [[rule]]
            name = "gitlab"
            from_domain = "gitlab.com"
            [[rule]]
            name = "receipts"
            subject = "*receipt*"
            read = "later"
        "#).unwrap();
        let m = merge(&base, &p).unwrap();
        let names: Vec<_> = m.rules.rules.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["receipts", "github", "gitlab", "newsletters"]);
        assert_eq!((m.added.len(), m.replaced, m.removed), (2, vec!["receipts".to_string()], vec!["people-i-know".to_string()]));
    }

    #[test]
    fn merge_rejects_unknown_targets_and_invalid_results() {
        let base = RulesFile::parse(crate::rules::SAMPLE).unwrap();
        let bad: Proposal = toml::from_str("remove = ['nope']").unwrap();
        assert!(merge(&base, &bad).is_err());
        let bad: Proposal = toml::from_str("[[rule]]\nname = 'x'\ntags = ['no-conditions']").unwrap();
        assert!(merge(&base, &bad).is_err());
    }
}
