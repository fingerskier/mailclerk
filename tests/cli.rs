//! End-to-end run of the CLI against a `local` account (a directory of .eml files).
//! No network, no real mailbox.

use std::path::{Path, PathBuf};
use std::process::Command;

struct Env {
    home: tempfile::TempDir,
    mail: PathBuf,
}

impl Env {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let mail = home.path().join("mail");
        let inbox = mail.join("INBOX");
        std::fs::create_dir_all(&inbox).unwrap();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inbox");
        for e in std::fs::read_dir(src).unwrap() {
            let e = e.unwrap();
            std::fs::copy(e.path(), inbox.join(e.file_name())).unwrap();
        }
        let env = Env { home, mail };
        env.ok(&["init"]);
        std::fs::write(env.cfg("config.toml"), format!(
            "[[account]]\nname = \"home\"\nkind = \"local\"\npath = {:?}\n", env.mail.display().to_string()
        )).unwrap();
        env
    }

    fn cfg(&self, f: &str) -> PathBuf { self.home.path().join("config").join(f) }

    fn run(&self, args: &[&str]) -> (bool, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_mailclerk"))
            .args(args)
            .env("MAILCLERK_HOME", self.home.path())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
        (out.status.success(), text)
    }

    fn ok(&self, args: &[&str]) -> String {
        let (ok, text) = self.run(args);
        assert!(ok, "mailclerk {args:?} failed:\n{text}");
        text
    }

    fn has(&self, folder: &str, file: &str) -> bool { self.mail.join(folder).join(file).exists() }
}

#[test]
fn full_loop() {
    let e = Env::new();

    // Settings live under MAILCLERK_HOME, not the working directory.
    let paths = e.ok(&["paths"]);
    assert!(paths.contains(&e.home.path().display().to_string()));

    let out = e.ok(&["sync"]);
    assert!(out.contains("home         6 new"), "{out}");
    assert!(e.ok(&["sync"]).contains("0 new"), "second sync is incremental");

    // Sample rules know the friend, the receipt, and the two bulk senders; vendor + alert are unknown.
    let q: serde_json::Value = serde_json::from_str(&e.ok(&["review"])).unwrap();
    let mut subjects: Vec<_> = q["items"].as_array().unwrap().iter()
        .map(|i| i["subject"].as_str().unwrap().to_string()).collect();
    subjects.sort();
    assert_eq!(subjects, ["Renewal quote for 2027", "[ALERT] disk usage 91%"]);

    // An AI-style proposal: two rules and one pinned message.
    let prop = e.home.path().join("proposal.toml");
    std::fs::write(&prop, r#"
        insert_before = "newsletters"

        [[rule]]
        name = "github"
        note = "Proposed from review: GitHub notifications"
        from_domain = "github.com"
        tags = ["dev"]
        archive = true

        [[rule]]
        name = "alerts"
        from_domain = "status.example"
        tags = ["alert"]
        read = "now"

        [[decision]]
        key = "home/vendor-1@vendor.example"
        read = "now"
        tags = ["vendor"]
    "#).unwrap();

    let before = std::fs::read_to_string(e.cfg("rules.toml")).unwrap();
    let preview = e.ok(&["rules", "apply", prop.to_str().unwrap()]);
    assert!(preview.contains("+ github") && preview.contains("+ alerts"), "{preview}");
    assert!(preview.contains("newsletters -> github: 1 message(s)"), "{preview}");
    assert!(preview.contains("Review queue: 2 -> 0"), "{preview}");
    assert_eq!(std::fs::read_to_string(e.cfg("rules.toml")).unwrap(), before, "dry run writes nothing");

    e.ok(&["rules", "apply", prop.to_str().unwrap(), "--write"]);
    let after = std::fs::read_to_string(e.cfg("rules.toml")).unwrap();
    assert!(after.contains("name = \"github\""));
    assert_eq!(std::fs::read_dir(e.home.path().join("data/rules-history")).unwrap().count(), 1);
    e.ok(&["rules", "check"]);
    assert!(e.ok(&["review"]).contains("\"queue_size\": 0"));

    // Sorting is a dry run until --apply.
    let dry = e.ok(&["sort"]);
    assert!(dry.contains("[dry-run]") && dry.contains("move:Archive"), "{dry}");
    assert!(e.has("INBOX", "02-receipt.eml"));
    e.ok(&["sort", "--apply"]);
    assert!(e.has("Archive", "02-receipt.eml") && e.has("Archive", "04-github.eml"));
    assert!(!e.has("INBOX", "02-receipt.eml"));
    assert!(e.ok(&["sort"]).contains("Nothing to sort"), "applied ops are not repeated");

    // Weekly cleanup: the old newsletter (cleanup_after_days = 14) goes to Trash, nothing is deleted.
    let dry = e.ok(&["cleanup"]);
    assert!(dry.contains("newsletters (1 message(s)") && dry.contains("This week in Rust"), "{dry}");
    assert!(e.has("INBOX", "03-newsletter.eml"));
    e.ok(&["cleanup", "--apply"]);
    assert!(e.has("Trash", "03-newsletter.eml"));
    assert!(e.ok(&["cleanup"]).contains("No cleanup due"));

    // Read list: friend, alert and the pinned vendor mail are "now"; GitHub is "later"; receipts skipped.
    let d: serde_json::Value = serde_json::from_str(&e.ok(&["digest", "--hours", "100000", "--json"])).unwrap();
    let subj = |sec: &str| -> Vec<String> {
        let mut v: Vec<String> = d[sec].as_array().unwrap().iter().map(|i| i["subject"].as_str().unwrap().into()).collect();
        v.sort();
        v
    };
    assert_eq!(subj("Read now"), ["Lunch Thursday?", "Renewal quote for 2027", "[ALERT] disk usage 91%"]);
    assert_eq!(subj("Later"), ["Re: [fingerskier/mailclerk] Add IMAP backend (PR #1)"]);
    assert!(subj("Not sorted yet").is_empty());
    assert!(!d.to_string().contains("receipt"));

    let st = e.ok(&["status"]);
    assert!(st.contains("review queue       0") && st.contains("pending actions    0"), "{st}");
}

#[test]
fn bad_proposal_is_rejected_and_nothing_written() {
    let e = Env::new();
    e.ok(&["sync"]);
    let prop = e.home.path().join("bad.toml");
    std::fs::write(&prop, "[[rule]]\nname = \"x\"\nsubject = \"/(/\"\n").unwrap();
    let before = std::fs::read_to_string(e.cfg("rules.toml")).unwrap();
    let (ok, out) = e.run(&["rules", "apply", prop.to_str().unwrap(), "--write"]);
    assert!(!ok && out.contains("bad pattern"), "{out}");
    assert_eq!(std::fs::read_to_string(e.cfg("rules.toml")).unwrap(), before);
}

#[test]
fn init_never_overwrites() {
    let e = Env::new();
    let custom = std::fs::read_to_string(e.cfg("config.toml")).unwrap();
    assert!(e.ok(&["init"]).contains("kept"));
    assert_eq!(std::fs::read_to_string(e.cfg("config.toml")).unwrap(), custom);
}
