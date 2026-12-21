//! The rules file: an ordered list of `[[rule]]` tables. Plain code evaluates them, so
//! classification is fast, free, deterministic and explainable. AI only edits this file.
//!
//! Patterns are case-insensitive globs (`*@github.com`), or regexes written `/.../`.
//! A field may be a single pattern or a list (any one matching is enough).
//! All conditions present on a rule must match. Rules apply in order; the first match
//! wins for single-valued actions, tags accumulate, and `stop = false` lets later rules add more.

use crate::message::Message;
use anyhow::{bail, Context, Result};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct RulesFile {
    #[serde(default = "d_version")]
    pub version: u32,
    #[serde(default, rename = "rule")]
    pub rules: Vec<Rule>,
}
fn d_version() -> u32 { 1 }

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Read {
    /// Goes at the top of the read list.
    Now,
    /// Listed, lower down.
    #[default]
    Later,
    /// Not listed at all.
    Skip,
}

impl Read {
    pub fn as_str(self) -> &'static str {
        match self { Read::Now => "now", Read::Later => "later", Read::Skip => "skip" }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum Patterns {
    One(String),
    Many(Vec<String>),
}
impl Patterns {
    fn iter(&self) -> impl Iterator<Item = &String> {
        match self { Patterns::One(s) => std::slice::from_ref(s).iter(), Patterns::Many(v) => v.iter() }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub name: String,
    /// Free text kept with the rule (why it exists, who proposed it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,

    // ---- conditions ----
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Patterns>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<Patterns>,
    /// Sender address, e.g. `*@github.com`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Patterns>,
    /// Sender domain; also matches its subdomains (`github.com` matches `noreply.github.com`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_domain: Option<Patterns>,
    /// Any To/Cc address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Patterns>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<Patterns>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_id: Option<Patterns>,
    /// Bulk-mail signal: true if the message carries List-Unsubscribe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_unsubscribe: Option<bool>,
    /// Arbitrary headers: `header = { "x-mailer" = "*mailchimp*" }`. Present-but-any: `"*"`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub header: BTreeMap<String, Patterns>,

    // ---- actions ----
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<Read>,
    /// Move to this folder.
    #[serde(default, rename = "move", skip_serializing_if = "Option::is_none")]
    pub move_to: Option<String>,
    /// Move to the account's archive folder.
    #[serde(default, skip_serializing_if = "is_false")]
    pub archive: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mark_read: bool,
    /// Weekly cleanup proposes trashing these once older than N days.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_after_days: Option<u32>,
    /// Matched, but still send to the review queue (tricky senders).
    #[serde(default, skip_serializing_if = "is_false")]
    pub review: bool,
    /// Stop evaluating later rules after this one matches. Default true.
    #[serde(default = "d_true", skip_serializing_if = "is_true")]
    pub stop: bool,
}
fn d_true() -> bool { true }
fn is_true(b: &bool) -> bool { *b }
fn is_false(b: &bool) -> bool { !*b }

/// Where a message ends up. Destinations stay symbolic until applied to an account.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Decision {
    /// Names of matching rules, in order. Empty = unknown.
    pub rules: Vec<String>,
    pub tags: BTreeSet<String>,
    pub read: Read,
    pub dest: Option<Dest>,
    pub mark_read: bool,
    pub cleanup_after_days: Option<u32>,
    pub review: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Dest {
    Archive,
    Folder(String),
}

impl Decision {
    pub fn is_unknown(&self) -> bool { self.rules.is_empty() }
}

/// A rule with its patterns compiled.
struct Compiled {
    rule: Rule,
    conds: Vec<(Field, Vec<Regex>)>,
}

#[derive(Clone)]
enum Field { Account, Folder, From, FromDomain, To, Subject, ListId, Header(String) }

pub struct Engine {
    compiled: Vec<Compiled>,
}

impl RulesFile {
    pub fn parse(text: &str) -> Result<Self> {
        let f: Self = toml::from_str(text)?;
        Engine::new(&f)?; // validate
        Ok(f)
    }
    pub fn load(path: &std::path::Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading {} (run `mailclerk init` first)", path.display()))?;
        Self::parse(&text).with_context(|| format!("in {}", path.display()))
    }
    pub fn to_toml(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }
}

impl Engine {
    pub fn new(file: &RulesFile) -> Result<Self> {
        let mut names = BTreeSet::new();
        let compiled = file.rules.iter().map(|r| {
            if r.name.trim().is_empty() { bail!("a rule has an empty name"); }
            if !names.insert(r.name.clone()) { bail!("duplicate rule name `{}`", r.name); }
            compile(r).with_context(|| format!("rule `{}`", r.name))
        }).collect::<Result<_>>()?;
        Ok(Engine { compiled })
    }

    pub fn classify(&self, m: &Message) -> Decision {
        let mut d = Decision::default();
        let mut read = None;
        for c in &self.compiled {
            if !matches(c, m) { continue; }
            let r = &c.rule;
            d.rules.push(r.name.clone());
            d.tags.extend(r.tags.iter().cloned());
            read = read.or(r.read);
            if d.dest.is_none() {
                d.dest = r.move_to.clone().map(Dest::Folder).or(r.archive.then_some(Dest::Archive));
            }
            d.cleanup_after_days = d.cleanup_after_days.or(r.cleanup_after_days);
            d.mark_read |= r.mark_read;
            d.review |= r.review;
            if r.stop { break; }
        }
        d.read = read.unwrap_or_default();
        if d.rules.is_empty() { d.review = true; }
        d
    }
}

fn compile(r: &Rule) -> Result<Compiled> {
    let mut conds = Vec::new();
    let mut add = |f: Field, p: &Option<Patterns>, domain: bool| -> Result<()> {
        if let Some(p) = p {
            conds.push((f, p.iter().map(|s| pattern(s, domain)).collect::<Result<_>>()?));
        }
        Ok(())
    };
    add(Field::Account, &r.account, false)?;
    add(Field::Folder, &r.folder, false)?;
    add(Field::From, &r.from, false)?;
    add(Field::FromDomain, &r.from_domain, true)?;
    add(Field::To, &r.to, false)?;
    add(Field::Subject, &r.subject, false)?;
    add(Field::ListId, &r.list_id, false)?;
    for (h, p) in &r.header {
        add(Field::Header(h.to_ascii_lowercase()), &Some(p.clone()), false)?;
    }
    if conds.is_empty() && r.list_unsubscribe.is_none() {
        bail!("has no conditions (use `from = \"*\"` for a deliberate catch-all)");
    }
    Ok(Compiled { rule: r.clone(), conds })
}

/// Glob (`*`, `?`) or `/regex/`, case-insensitive, anchored for globs.
/// Domain patterns also accept subdomains.
fn pattern(p: &str, domain: bool) -> Result<Regex> {
    let src = if p.len() >= 2 && p.starts_with('/') && p.ends_with('/') {
        p[1..p.len() - 1].to_string()
    } else {
        let mut s = String::from("^");
        if domain { s.push_str(r"(?:.*\.)?"); }
        for ch in p.chars() {
            match ch {
                '*' => s.push_str(".*"),
                '?' => s.push('.'),
                c => s.push_str(&regex::escape(&c.to_string())),
            }
        }
        s.push('$');
        s
    };
    RegexBuilder::new(&src).case_insensitive(true).build()
        .with_context(|| format!("bad pattern `{p}`"))
}

fn matches(c: &Compiled, m: &Message) -> bool {
    if let Some(want) = c.rule.list_unsubscribe {
        if m.list_unsubscribe != want { return false; }
    }
    c.conds.iter().all(|(f, res)| {
        let any = |v: &str| res.iter().any(|re| re.is_match(v));
        match f {
            Field::Account => any(&m.account),
            Field::Folder => any(&m.folder),
            Field::From => any(&m.from),
            Field::FromDomain => any(m.sender_domain()),
            Field::To => m.to.iter().any(|t| any(t)),
            Field::Subject => any(&m.subject),
            Field::ListId => m.list_id.as_deref().is_some_and(any),
            Field::Header(h) => m.headers.get(h).is_some_and(|v| any(v)),
        }
    })
}

pub const SAMPLE: &str = r#"# mailclerk rules. Evaluated top to bottom; see README for every field.
# `mailclerk review` exports what no rule matched; proposals come back via `mailclerk rules apply`.
version = 1

[[rule]]
name = "people-i-know"
note = "Direct mail from people; edit the list."
from = ["*@yourdomain.com"]
read = "now"

[[rule]]
name = "receipts"
subject = ["*receipt*", "*order confirm*", "*invoice*"]
tags = ["receipt"]
read = "skip"
archive = true

[[rule]]
name = "newsletters"
note = "Anything with List-Unsubscribe that no earlier rule claimed."
list_unsubscribe = true
tags = ["bulk"]
read = "skip"
cleanup_after_days = 14
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(from: &str, subject: &str, unsub: bool) -> Message {
        Message {
            account: "a".into(), folder: "INBOX".into(), loc: "1".into(),
            message_id: format!("{subject}@x"), from: from.into(), from_name: String::new(),
            to: vec!["me@x.org".into()], subject: subject.into(), date: 0,
            list_id: None, list_unsubscribe: unsub, seen: false, size: 0,
            headers: BTreeMap::new(),
        }
    }

    fn engine(src: &str) -> Engine { Engine::new(&RulesFile::parse(src).unwrap()).unwrap() }

    #[test]
    fn sample_is_valid() { RulesFile::parse(SAMPLE).unwrap(); }

    #[test]
    fn first_match_wins_and_unknown_goes_to_review() {
        let e = engine(SAMPLE);
        let d = e.classify(&msg("shop@store.com", "Your receipt #12", true));
        assert_eq!(d.rules, vec!["receipts"]);
        assert_eq!(d.read, Read::Skip);
        assert_eq!(d.dest, Some(Dest::Archive));
        assert!(!d.review);

        let d = e.classify(&msg("news@substack.com", "Weekly", true));
        assert_eq!(d.rules, vec!["newsletters"]);
        assert_eq!(d.cleanup_after_days, Some(14));

        let d = e.classify(&msg("stranger@else.org", "hello", false));
        assert!(d.is_unknown() && d.review);
        assert_eq!(d.read, Read::Later);
    }

    #[test]
    fn domain_matches_subdomains_and_globs_are_anchored() {
        let e = engine("[[rule]]\nname='gh'\nfrom_domain='github.com'\ntags=['gh']");
        assert!(!e.classify(&msg("x@noreply.github.com", "s", false)).is_unknown());
        assert!(e.classify(&msg("x@notgithub.com", "s", false)).is_unknown());
    }

    #[test]
    fn non_stop_rules_accumulate_tags_first_scalar_wins() {
        let e = engine(r#"
            [[rule]]
            name = "tag-dev"
            subject = "/\\[(ci|build)\\]/"
            tags = ["dev"]
            read = "later"
            stop = false
            [[rule]]
            name = "ci-fail"
            subject = "*fail*"
            tags = ["alert"]
            read = "now"
            review = true
        "#);
        let d = e.classify(&msg("ci@x.com", "[CI] build FAILED", false));
        assert_eq!(d.rules, vec!["tag-dev", "ci-fail"]);
        assert_eq!(d.tags.iter().collect::<Vec<_>>(), vec!["alert", "dev"]);
        assert_eq!(d.read, Read::Later);
        assert!(d.review);
    }

    #[test]
    fn header_and_list_id_conditions() {
        let e = engine(r#"
            [[rule]]
            name = "mc"
            header = { "x-mailer" = "*mailchimp*" }
            [[rule]]
            name = "lists"
            list_id = "*.lists.example.org"
        "#);
        let mut m = msg("a@b.c", "s", false);
        m.headers.insert("x-mailer".into(), "MailChimp Mailer".into());
        assert_eq!(e.classify(&m).rules, vec!["mc"]);
        let mut m = msg("a@b.c", "s", false);
        m.list_id = Some("dev.lists.example.org".into());
        assert_eq!(e.classify(&m).rules, vec!["lists"]);
    }

    #[test]
    fn rejects_bad_files() {
        assert!(RulesFile::parse("[[rule]]\nname='x'\ntags=['a']").is_err(), "no conditions");
        assert!(RulesFile::parse("[[rule]]\nname='x'\nfrom='*'\n[[rule]]\nname='x'\nfrom='*'").is_err(), "dupe");
        assert!(RulesFile::parse("[[rule]]\nname='x'\nsubject='/(/'").is_err(), "regex");
        assert!(RulesFile::parse("[[rule]]\nname='x'\nfrom='*'\nbogus=1").is_err(), "unknown field");
    }

    #[test]
    fn round_trips_through_toml() {
        let f = RulesFile::parse(SAMPLE).unwrap();
        assert_eq!(RulesFile::parse(&f.to_toml().unwrap()).unwrap(), f);
    }
}
