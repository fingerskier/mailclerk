//! Mailbox access. Every account speaks IMAP except `local`, a directory of `.eml` files used
//! for offline tests and demos. Sync only reads (EXAMINE); changes happen in `apply`.

mod imap;
mod local;

use crate::config::{Account, Source, TagMode};
use crate::message::Message;
use crate::paths::Paths;
use crate::store::Cursor;
use anyhow::Result;

/// One change to one message on the server.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Tag(Vec<String>),
    MarkRead,
    Move(String),
}

impl Op {
    /// Stable id recorded once applied, so ops are never repeated.
    pub fn id(&self) -> String {
        match self {
            Op::Tag(t) => format!("tag:{}", t.join(",")),
            Op::MarkRead => "read".into(),
            Op::Move(f) => format!("move:{f}"),
        }
    }
}

pub struct Fetched {
    pub messages: Vec<Message>,
    pub cursor: Cursor,
}

pub trait Backend {
    /// New messages in `folder` after `cursor`; with no cursor, those since `since` (unix secs).
    fn fetch(&mut self, folder: &str, cursor: Option<Cursor>, since: i64) -> Result<Fetched>;
    /// Carry out `op`. Returns the message's new locator if it moved (empty = look up by Message-ID).
    fn apply(&mut self, m: &Message, op: &Op, tags: TagMode) -> Result<Option<String>>;
    fn close(&mut self) {}
}

pub fn open(account: &Account, paths: &Paths) -> Result<Box<dyn Backend>> {
    Ok(match &account.source {
        Source::Local { path } => Box::new(local::Local::new(&account.name, path.clone())),
        Source::Imap { .. } => Box::new(imap::Imap::connect(account, paths)?),
    })
}
