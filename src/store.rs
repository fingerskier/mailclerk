//! The local index (SQLite in the data dir). Holds header metadata, each message's decision,
//! which actions have been applied, and per-folder sync cursors. No bodies are stored.

use crate::message::Message;
use crate::rules::Decision;
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

pub struct Store {
    db: Connection,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub msg: Message,
    pub decision: Option<Decision>,
    /// `rules` (recomputed on every classify) or `manual` (pinned by an applied review proposal).
    pub source: String,
    /// Op ids already carried out on the server.
    pub applied: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub uidvalidity: u32,
    pub last_uid: u32,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS messages (
               key TEXT PRIMARY KEY,
               account TEXT NOT NULL,
               date INTEGER NOT NULL,
               msg TEXT NOT NULL,
               decision TEXT,
               source TEXT NOT NULL DEFAULT 'rules',
               applied TEXT NOT NULL DEFAULT '[]',
               first_seen INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS messages_date ON messages(date);
             CREATE TABLE IF NOT EXISTS cursors (
               account TEXT NOT NULL, folder TEXT NOT NULL,
               uidvalidity INTEGER NOT NULL, last_uid INTEGER NOT NULL,
               PRIMARY KEY (account, folder)
             );
             CREATE TABLE IF NOT EXISTS kv (k TEXT PRIMARY KEY, v TEXT NOT NULL);",
        )?;
        crate::paths::private(path)?;
        Ok(Self { db })
    }

    /// Insert a new message, or refresh location/flags of a known one. Returns true if new.
    pub fn upsert(&self, m: &Message, now: i64) -> Result<bool> {
        let json = serde_json::to_string(m)?;
        let n = self.db.execute(
            "INSERT INTO messages (key, account, date, msg, first_seen) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(key) DO NOTHING",
            params![m.key(), m.account, m.date, json, now],
        )?;
        if n == 0 {
            self.db.execute("UPDATE messages SET msg = ?2 WHERE key = ?1", params![m.key(), json])?;
        }
        Ok(n == 1)
    }

    pub fn rows(&self) -> Result<Vec<Row>> {
        let mut st = self.db.prepare(
            "SELECT msg, decision, source, applied FROM messages ORDER BY date DESC",
        )?;
        let rows = st.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
        })?;
        rows.map(|r| {
            let (m, d, source, applied) = r?;
            Ok(Row {
                msg: serde_json::from_str(&m)?,
                decision: d.map(|d| serde_json::from_str(&d)).transpose()?,
                source,
                applied: serde_json::from_str(&applied)?,
            })
        }).collect()
    }

    pub fn set_decision(&self, key: &str, d: &Decision, source: &str) -> Result<()> {
        self.db.execute(
            "UPDATE messages SET decision = ?2, source = ?3 WHERE key = ?1",
            params![key, serde_json::to_string(d)?, source],
        )?;
        Ok(())
    }

    pub fn mark_applied(&self, key: &str, op: &str) -> Result<()> {
        let cur: String = self.db.query_row("SELECT applied FROM messages WHERE key = ?1", [key], |r| r.get(0))?;
        let mut v: Vec<String> = serde_json::from_str(&cur)?;
        if !v.iter().any(|o| o == op) { v.push(op.into()); }
        self.db.execute("UPDATE messages SET applied = ?2 WHERE key = ?1", params![key, serde_json::to_string(&v)?])?;
        Ok(())
    }

    /// After a move the message has a new folder and (unknown) UID.
    pub fn relocate(&self, key: &str, folder: &str, loc: &str) -> Result<()> {
        let cur: String = self.db.query_row("SELECT msg FROM messages WHERE key = ?1", [key], |r| r.get(0))?;
        let mut m: Message = serde_json::from_str(&cur)?;
        m.folder = folder.into();
        m.loc = loc.into();
        self.db.execute("UPDATE messages SET msg = ?2 WHERE key = ?1", params![key, serde_json::to_string(&m)?])?;
        Ok(())
    }

    pub fn cursor(&self, account: &str, folder: &str) -> Result<Option<Cursor>> {
        Ok(self.db.query_row(
            "SELECT uidvalidity, last_uid FROM cursors WHERE account = ?1 AND folder = ?2",
            [account, folder],
            |r| Ok(Cursor { uidvalidity: r.get(0)?, last_uid: r.get(1)? }),
        ).optional()?)
    }

    pub fn set_cursor(&self, account: &str, folder: &str, c: Cursor) -> Result<()> {
        self.db.execute(
            "INSERT INTO cursors (account, folder, uidvalidity, last_uid) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(account, folder) DO UPDATE SET uidvalidity = ?3, last_uid = ?4",
            params![account, folder, c.uidvalidity, c.last_uid],
        )?;
        Ok(())
    }

    pub fn get(&self, k: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT v FROM kv WHERE k = ?1", [k], |r| r.get(0)).optional()?)
    }

    pub fn put(&self, k: &str, v: &str) -> Result<()> {
        self.db.execute("INSERT INTO kv (k, v) VALUES (?1, ?2) ON CONFLICT(k) DO UPDATE SET v = ?2", [k, v])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::Read;

    #[test]
    fn upsert_decide_apply_relocate() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("i.db")).unwrap();
        let m = Message::from_headers("a", "INBOX", "5", b"From: x@y.z\r\nMessage-ID: <m1@y>\r\nSubject: hi\r\n\r\n");
        assert!(s.upsert(&m, 1).unwrap());
        assert!(!s.upsert(&m, 2).unwrap());
        let d = Decision { rules: vec!["r".into()], read: Read::Now, ..Default::default() };
        s.set_decision(&m.key(), &d, "rules").unwrap();
        s.mark_applied(&m.key(), "read").unwrap();
        s.mark_applied(&m.key(), "read").unwrap();
        s.relocate(&m.key(), "Archive", "").unwrap();
        let rows = s.rows().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision.as_ref().unwrap().read, Read::Now);
        assert_eq!(rows[0].applied, vec!["read"]);
        assert_eq!(rows[0].msg.folder, "Archive");

        assert_eq!(s.cursor("a", "INBOX").unwrap(), None);
        s.set_cursor("a", "INBOX", Cursor { uidvalidity: 3, last_uid: 9 }).unwrap();
        assert_eq!(s.cursor("a", "INBOX").unwrap().unwrap().last_uid, 9);
    }
}
