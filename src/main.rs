//! mailclerk: rules-first email triage. Cheap deterministic rules sort the bulk; the leftovers
//! go to a review queue that an AI (or you) turns into new rules.

mod backend;
mod cmd;
mod config;
mod message;
mod oauth;
mod paths;
mod rules;
mod secret;
mod store;

use anyhow::Result;
use clap::{Parser, Subcommand};
use cmd::Ctx;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "mailclerk", version, about = "Rules-first email triage across IMAP accounts")]
struct Cli {
    /// Limit to one account.
    #[arg(short, long, global = true)]
    account: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create config.toml and rules.toml outside the repo (never overwrites).
    Init,
    /// Show where config, rules, index and tokens live.
    Paths,
    /// List configured accounts and their auth state.
    Accounts,
    /// OAuth sign-in for a Gmail or Microsoft 365 account.
    Login { name: String },
    /// Counts: indexed, review queue, pending actions, cleanup due.
    Status,
    /// Fetch new message headers (read-only) and classify them.
    Sync,
    /// Re-run rules over the index after editing rules.toml.
    Classify,
    /// Tag, mark and move messages per their rules. Dry run unless --apply.
    Sort {
        #[arg(long)]
        apply: bool,
    },
    /// The read list: `now`, then `later`, then not-yet-sorted mail.
    Digest {
        /// Look back this many hours (default: since the last --mark, else config).
        #[arg(long)]
        hours: Option<i64>,
        /// Remember now as the start of the next digest.
        #[arg(long)]
        mark: bool,
        #[arg(long)]
        json: bool,
    },
    /// Weekly cleanup proposal: rule-expired mail to move to trash. Dry run unless --apply.
    Cleanup {
        #[arg(long)]
        apply: bool,
    },
    /// Export the review queue (unmatched or tricky mail) as JSON for an AI to propose rules.
    Review {
        #[arg(long, default_value_t = 200)]
        limit: usize,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Validate and apply rule proposals.
    Rules {
        #[command(subcommand)]
        cmd: RulesCmd,
    },
}

#[derive(Subcommand)]
enum RulesCmd {
    /// Validate rules.toml.
    Check,
    /// Preview a proposal against the index; --write saves it (old rules go to rules-history/).
    Apply {
        file: PathBuf,
        #[arg(long)]
        write: bool,
    },
}

fn main() {
    if let Err(e) = run(Cli::parse()) {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    let acct = cli.account.as_deref();
    match cli.cmd {
        Cmd::Init => cmd::setup::init(),
        Cmd::Paths => cmd::setup::paths(),
        Cmd::Accounts => cmd::setup::accounts(),
        Cmd::Login { name } => cmd::setup::login(&name),
        Cmd::Status => cmd::setup::status(&Ctx::load()?),
        Cmd::Sync => cmd::sync::run(&Ctx::load()?, acct),
        Cmd::Classify => cmd::sync::classify(&Ctx::load()?),
        Cmd::Sort { apply } => cmd::act::sort(&Ctx::load()?, acct, apply),
        Cmd::Digest { hours, mark, json } => cmd::digest::run(&Ctx::load()?, acct, hours, mark, json),
        Cmd::Cleanup { apply } => cmd::act::cleanup(&Ctx::load()?, acct, apply),
        Cmd::Review { limit, out } => cmd::review::export(&Ctx::load()?, acct, limit, out.as_deref()),
        Cmd::Rules { cmd: RulesCmd::Check } => {
            let p = paths::Paths::resolve()?;
            let f = rules::RulesFile::load(&p.rules_file())?;
            println!("{} rule(s) OK in {}", f.rules.len(), p.rules_file().display());
            Ok(())
        }
        Cmd::Rules { cmd: RulesCmd::Apply { file, write } } => cmd::review::apply(&Ctx::load()?, &file, write),
    }
}
