//! `kind = "local"`: `<path>/<folder>/*.eml`. Moves are renames; tags and flags stay in the index.

use super::{Backend, Fetched, Op};
use crate::config::TagMode;
use crate::message::Message;
use crate::store::Cursor;
use anyhow::{Context, Result};
use std::path::PathBuf;

pub struct Local {
    account: String,
    root: PathBuf,
}

impl Local {
    pub fn new(account: &str, root: PathBuf) -> Self {
        Self { account: account.into(), root }
    }
}

impl Backend for Local {
    fn fetch(&mut self, folder: &str, _cursor: Option<Cursor>, _since: i64) -> Result<Fetched> {
        let dir = self.root.join(folder);
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .with_context(|| format!("reading {}", dir.display()))?
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".eml"))
            .collect();
        names.sort();
        let messages = names.iter().map(|n| {
            let raw = std::fs::read(dir.join(n))?;
            let head_end = find_blank_line(&raw).unwrap_or(raw.len());
            Ok(Message::from_headers(&self.account, folder, n, &raw[..head_end]))
        }).collect::<Result<_>>()?;
        Ok(Fetched { messages, cursor: Cursor { uidvalidity: 1, last_uid: names.len() as u32 } })
    }

    fn apply(&mut self, m: &Message, op: &Op, _tags: TagMode) -> Result<Option<String>> {
        if let Op::Move(dest) = op {
            let to = self.root.join(dest);
            std::fs::create_dir_all(&to)?;
            std::fs::rename(self.root.join(&m.folder).join(&m.loc), to.join(&m.loc))
                .with_context(|| format!("moving {} to {dest}", m.loc))?;
            return Ok(Some(m.loc.clone()));
        }
        Ok(None)
    }
}

fn find_blank_line(raw: &[u8]) -> Option<usize> {
    raw.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
        .or_else(|| raw.windows(2).position(|w| w == b"\n\n").map(|i| i + 2))
}
