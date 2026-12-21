//! IMAP over TLS (rustls), with LOGIN or SASL XOAUTH2.

use super::{Backend, Fetched, Op};
use crate::config::{Account, Auth, Security, Source, TagMode};
use crate::message::Message;
use crate::paths::Paths;
use crate::store::Cursor;
use crate::{oauth, secret};
use anyhow::{anyhow, bail, Context, Result};
use imap::{ClientBuilder, Connection, ConnectionMode, Session, TlsKind};

pub struct Imap {
    account: String,
    session: Session<Connection>,
    selected: Option<(String, bool)>, // (folder, writable)
}

struct XOAuth2 { user: String, token: String }
impl imap::Authenticator for XOAuth2 {
    type Response = String;
    fn process(&self, _: &[u8]) -> String {
        format!("user={}\x01auth=Bearer {}\x01\x01", self.user, self.token)
    }
}

impl Imap {
    pub fn connect(account: &Account, paths: &Paths) -> Result<Self> {
        let Source::Imap { host, port, username, auth, security } = &account.source else { unreachable!() };
        let mode = match security {
            Security::Tls => ConnectionMode::Tls,
            Security::Starttls => ConnectionMode::StartTls,
            Security::Plain => ConnectionMode::Plaintext,
        };
        let client = ClientBuilder::new(host.as_str(), *port)
            .mode(mode)
            .tls_kind(TlsKind::Rust)
            .connect()
            .with_context(|| format!("connecting to {host}:{port}"))?;
        let session = match auth {
            Auth::Password { password_cmd, password_env } => {
                let pw = secret::password(password_cmd.as_deref(), password_env.as_deref())?;
                client.login(username, pw).map_err(|(e, _)| anyhow!("login failed for {username}: {e}"))?
            }
            Auth::Oauth2 { .. } => {
                let token = oauth::access_token(account, paths)?;
                client
                    .authenticate("XOAUTH2", &XOAuth2 { user: username.clone(), token })
                    .map_err(|(e, _)| anyhow!("XOAUTH2 failed for {username}: {e}"))?
            }
        };
        Ok(Self { account: account.name.clone(), session, selected: None })
    }

    fn open(&mut self, folder: &str, writable: bool) -> Result<()> {
        if self.selected.as_ref().is_some_and(|(f, w)| f == folder && (*w || !writable)) {
            return Ok(());
        }
        if writable { self.session.select(folder)?; } else { self.session.examine(folder)?; }
        self.selected = Some((folder.into(), writable));
        Ok(())
    }

    /// The message's UID in its current folder: its locator, or a Message-ID search after a move.
    fn uid(&mut self, m: &Message) -> Result<u32> {
        if let Ok(uid) = m.loc.parse() { return Ok(uid); }
        if m.message_id.is_empty() || m.message_id.contains(['"', '\\']) {
            bail!("cannot locate {} in {}: no usable Message-ID", m.key(), m.folder);
        }
        let found = self.session.uid_search(format!("HEADER Message-ID \"{}\"", m.message_id))?;
        found.into_iter().max().with_context(|| format!("{} not found in {}", m.message_id, m.folder))
    }
}

impl Backend for Imap {
    fn fetch(&mut self, folder: &str, cursor: Option<Cursor>, since: i64) -> Result<Fetched> {
        self.selected = None;
        let mb = self.session.examine(folder).with_context(|| format!("examining {folder}"))?;
        self.selected = Some((folder.into(), false));
        let uidvalidity = mb.uid_validity.unwrap_or(0);
        let mut uids: Vec<u32> = match cursor {
            Some(c) if c.uidvalidity == uidvalidity => {
                // `N:*` always returns the highest UID, so filter afterwards.
                self.session.uid_search(format!("UID {}:*", c.last_uid + 1))?
                    .into_iter().filter(|u| *u > c.last_uid).collect()
            }
            _ => {
                let day = chrono::DateTime::from_timestamp(since, 0).unwrap_or_default().format("%d-%b-%Y");
                self.session.uid_search(format!("SINCE {day}"))?.into_iter().collect()
            }
        };
        uids.sort_unstable();
        let last_uid = uids.last().copied().or(cursor.filter(|c| c.uidvalidity == uidvalidity).map(|c| c.last_uid)).unwrap_or(0);

        let mut messages = Vec::with_capacity(uids.len());
        for chunk in uids.chunks(200) {
            let set = chunk.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
            let fetches = self.session.uid_fetch(&set, "(UID FLAGS RFC822.SIZE BODY.PEEK[HEADER])")?;
            for f in fetches.iter() {
                let (Some(uid), Some(head)) = (f.uid, f.header()) else { continue };
                let mut m = Message::from_headers(&self.account, folder, &uid.to_string(), head);
                m.seen = f.flags().iter().any(|fl| matches!(fl, imap::types::Flag::Seen));
                m.size = f.size.unwrap_or(m.size);
                messages.push(m);
            }
        }
        Ok(Fetched { messages, cursor: Cursor { uidvalidity, last_uid } })
    }

    fn apply(&mut self, m: &Message, op: &Op, tags: TagMode) -> Result<Option<String>> {
        self.open(&m.folder, true)?;
        let uid = self.uid(m)?.to_string();
        match op {
            Op::MarkRead => { self.session.uid_store(&uid, "+FLAGS.SILENT (\\Seen)")?; }
            Op::Tag(t) => match tags {
                TagMode::Local => {}
                TagMode::Keyword => {
                    let kws: Vec<_> = t.iter().map(|t| keyword(t)).collect();
                    self.session.uid_store(&uid, format!("+FLAGS.SILENT ({})", kws.join(" ")))?;
                }
                TagMode::Gmail => {
                    let labels: Vec<_> = t.iter().map(|t| format!("\"mailclerk/{}\"", t.replace(['"', '\\'], ""))).collect();
                    self.session.uid_store(&uid, format!("+X-GM-LABELS.SILENT ({})", labels.join(" ")))?;
                }
            },
            Op::Move(dest) => {
                if self.session.uid_mv(&uid, dest).is_err() {
                    // No MOVE extension: COPY, then flag and expunge just this UID.
                    self.session.uid_copy(&uid, quote(dest))?;
                    self.session.uid_store(&uid, "+FLAGS.SILENT (\\Deleted)")?;
                    self.session.uid_expunge(&uid)?;
                }
                return Ok(Some(String::new()));
            }
        }
        Ok(None)
    }

    fn close(&mut self) {
        let _ = self.session.logout();
    }
}

/// IMAP keyword atom: `mc-` + tag with atom-special characters replaced.
fn keyword(tag: &str) -> String {
    let body: String = tag.chars()
        .map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' })
        .collect();
    format!("mc-{body}")
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Backend;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    #[test]
    fn keywords_are_atoms() {
        assert_eq!(keyword("bulk mail/(x)"), "mc-bulk_mail__x_");
    }

    const H10: &str = "From: A <a@x.org>\r\nSubject: one\r\nMessage-ID: <m10@x.org>\r\n\r\n";
    const H11: &str = "From: B <b@y.org>\r\nSubject: two\r\nMessage-ID: <m11@y.org>\r\nList-Unsubscribe: <mailto:u@y.org>\r\n\r\n";

    /// A scripted IMAP server on localhost. Returns its port and the commands it received.
    fn fake_server() -> (u16, Arc<Mutex<Vec<String>>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = log.clone();
        std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut w = s.try_clone().unwrap();
            let mut r = BufReader::new(s);
            w.write_all(b"* OK fake ready\r\n").unwrap();
            let mut line = String::new();
            while { line.clear(); r.read_line(&mut line).unwrap() > 0 } {
                let (tag, cmd) = line.trim_end().split_once(' ').unwrap();
                seen.lock().unwrap().push(cmd.to_string());
                if cmd.starts_with("AUTHENTICATE") {
                    w.write_all(b"+ \r\n").unwrap();
                    let mut resp = String::new();
                    r.read_line(&mut resp).unwrap();
                    seen.lock().unwrap().push(resp.trim_end().to_string());
                }
                let body = if cmd.starts_with("EXAMINE") || cmd.starts_with("SELECT") {
                    "* 2 EXISTS\r\n* OK [UIDVALIDITY 7] ok\r\n* OK [UIDNEXT 12] ok\r\n".to_string()
                } else if cmd.starts_with("UID SEARCH SINCE") {
                    "* SEARCH 10 11\r\n".into()
                } else if cmd.starts_with("UID SEARCH UID") {
                    "* SEARCH 11\r\n".into() // `12:*` still returns the highest UID
                } else if cmd.starts_with("UID SEARCH HEADER") {
                    "* SEARCH 5\r\n".into()
                } else if cmd.starts_with("UID FETCH") {
                    format!(
                        "* 1 FETCH (UID 10 FLAGS (\\Seen) RFC822.SIZE 900 BODY[HEADER] {{{}}}\r\n{H10})\r\n\
                         * 2 FETCH (UID 11 FLAGS () RFC822.SIZE 800 BODY[HEADER] {{{}}}\r\n{H11})\r\n",
                        H10.len(), H11.len())
                } else if cmd.starts_with("LOGOUT") {
                    "* BYE\r\n".into()
                } else {
                    String::new()
                };
                write!(w, "{body}{tag} OK done\r\n").unwrap();
                if cmd.starts_with("LOGOUT") { break; }
            }
        });
        (port, log)
    }

    #[test]
    fn xoauth2_uses_cached_token() {
        use base64::Engine;
        let (port, log) = fake_server();
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { config_dir: dir.path().into(), data_dir: dir.path().into() };
        paths.ensure().unwrap();
        std::fs::write(paths.tokens_dir().join("t.json"),
            r#"{"refresh_token":"r","access_token":"AT","expires_at":99999999999}"#).unwrap();
        let acct: Account = toml::from_str::<crate::config::Config>(&format!(
            "[[account]]\nname='t'\nkind='imap'\nhost='127.0.0.1'\nport={port}\nusername='me@co.com'\n\
             security='plain'\nauth={{method='oauth2',provider='microsoft',client_id='c'}}"
        )).unwrap().accounts.remove(0);
        Imap::connect(&acct, &paths).unwrap().close();
        let log = log.lock().unwrap().clone();
        assert_eq!(log[0], "AUTHENTICATE XOAUTH2");
        let sasl = base64::engine::general_purpose::STANDARD.decode(&log[1]).unwrap();
        assert_eq!(sasl, b"user=me@co.com\x01auth=Bearer AT\x01\x01");
    }

    fn account(port: u16, tags: &str) -> Account {
        std::env::set_var("MAILCLERK_FAKE_PW", "secret");
        toml::from_str::<crate::config::Config>(&format!(
            "[[account]]\nname='t'\nkind='imap'\nhost='127.0.0.1'\nport={port}\nusername='me@x.org'\n\
             security='plain'\ntags='{tags}'\nauth={{method='password',password_env='MAILCLERK_FAKE_PW'}}"
        )).unwrap().accounts.remove(0)
    }

    #[test]
    fn fetches_incrementally_and_applies_ops() {
        let (port, log) = fake_server();
        let paths = Paths { config_dir: "/nonexistent".into(), data_dir: "/nonexistent".into() };
        let mut be = Imap::connect(&account(port, "keyword"), &paths).unwrap();

        let got = be.fetch("INBOX", None, 0).unwrap();
        assert_eq!(got.cursor, Cursor { uidvalidity: 7, last_uid: 11 });
        assert_eq!(got.messages.len(), 2);
        assert_eq!((got.messages[0].loc.as_str(), got.messages[0].seen, got.messages[0].size), ("10", true, 900));
        assert_eq!(got.messages[1].subject, "two");
        assert!(got.messages[1].list_unsubscribe);

        let again = be.fetch("INBOX", Some(got.cursor), 0).unwrap();
        assert!(again.messages.is_empty(), "UID 11 is not new");
        assert_eq!(again.cursor.last_uid, 11);

        let m = &got.messages[0];
        be.apply(m, &Op::Tag(vec!["dev".into(), "a b".into()]), TagMode::Keyword).unwrap();
        be.apply(m, &Op::MarkRead, TagMode::Keyword).unwrap();
        assert_eq!(be.apply(m, &Op::Move("Archive".into()), TagMode::Keyword).unwrap(), Some(String::new()));
        // After a move the UID is unknown; the message is found again by Message-ID.
        let moved = Message { folder: "Archive".into(), loc: String::new(), ..m.clone() };
        be.apply(&moved, &Op::Tag(vec!["x".into()]), TagMode::Gmail).unwrap();
        be.close();

        let log = log.lock().unwrap().clone();
        let want = [
            "LOGIN \"me@x.org\" \"secret\"",
            "EXAMINE \"INBOX\"",
            "UID SEARCH SINCE 01-Jan-1970",
            "UID FETCH 10,11 (UID FLAGS RFC822.SIZE BODY.PEEK[HEADER])",
            "EXAMINE \"INBOX\"",
            "UID SEARCH UID 12:*",
            "SELECT \"INBOX\"",
            "UID STORE 10 +FLAGS.SILENT (mc-dev mc-a_b)",
            "UID STORE 10 +FLAGS.SILENT (\\Seen)",
            "UID MOVE 10 \"Archive\"",
            "SELECT \"Archive\"",
            "UID SEARCH HEADER Message-ID \"m10@x.org\"",
            "UID STORE 5 +X-GM-LABELS.SILENT (\"mailclerk/x\")",
            "LOGOUT",
        ];
        assert_eq!(log, want);
    }
}
