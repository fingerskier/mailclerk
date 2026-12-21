//! The header-only view of a message that rules match against.

use mail_parser::MessageParser;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Message {
    pub account: String,
    pub folder: String,
    /// Backend locator: the IMAP UID, or the file name for a local account.
    pub loc: String,
    pub message_id: String,
    pub from: String,
    pub from_name: String,
    pub to: Vec<String>,
    pub subject: String,
    /// Unix seconds.
    pub date: i64,
    pub list_id: Option<String>,
    pub list_unsubscribe: bool,
    pub seen: bool,
    pub size: u32,
    /// Lower-cased header name -> first value (whitespace-collapsed). Kept for `header` rules.
    pub headers: BTreeMap<String, String>,
}

impl Message {
    /// Build from raw header bytes. `loc` and `folder` come from the backend.
    pub fn from_headers(account: &str, folder: &str, loc: &str, raw: &[u8]) -> Self {
        let parsed = MessageParser::default().parse_headers(raw);
        let mut headers = BTreeMap::new();
        if let Some(p) = &parsed {
            for h in p.headers() {
                let name = h.name().to_ascii_lowercase();
                let start = h.offset_start() as usize;
                let end = (h.offset_end() as usize).min(raw.len());
                let value = String::from_utf8_lossy(raw.get(start..end).unwrap_or_default());
                headers.entry(name).or_insert_with(|| collapse(&value));
            }
        }
        let first = |n: &str| headers.get(n).cloned();
        let (from, from_name) = parsed
            .as_ref()
            .and_then(|p| p.from())
            .and_then(|a| a.first())
            .map(|a| (
                a.address().unwrap_or_default().to_ascii_lowercase(),
                a.name().unwrap_or_default().to_string(),
            ))
            .unwrap_or_default();
        let to = parsed
            .as_ref()
            .map(|p| {
                p.to().into_iter().chain(p.cc())
                    .flat_map(|a| a.iter())
                    .filter_map(|a| a.address().map(|s| s.to_ascii_lowercase()))
                    .collect()
            })
            .unwrap_or_default();
        let list_id = first("list-id").map(|v| {
            // `Name <id.example.com>` -> `id.example.com`
            v.rsplit_once('<').map(|(_, r)| r.trim_end_matches('>').to_string()).unwrap_or(v)
        });
        Message {
            account: account.into(),
            folder: folder.into(),
            loc: loc.into(),
            message_id: parsed.as_ref().and_then(|p| p.message_id()).unwrap_or_default().into(),
            subject: parsed.as_ref().and_then(|p| p.subject()).unwrap_or_default().into(),
            date: parsed.as_ref().and_then(|p| p.date()).map(|d| d.to_timestamp()).unwrap_or(0),
            list_unsubscribe: headers.contains_key("list-unsubscribe"),
            list_id,
            from,
            from_name,
            to,
            seen: false,
            size: raw.len() as u32,
            headers,
        }
    }

    pub fn sender_domain(&self) -> &str {
        self.from.rsplit_once('@').map(|(_, d)| d).unwrap_or("")
    }

    /// Stable key for the index.
    pub fn key(&self) -> String {
        if self.message_id.is_empty() {
            format!("{}/{}/{}", self.account, self.folder, self.loc)
        } else {
            format!("{}/{}", self.account, self.message_id)
        }
    }
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW: &[u8] = b"From: \"GitHub\" <Notifications@GitHub.com>\r\n\
To: me@example.com\r\n\
Subject: [repo] PR merged\r\n\
Date: Mon, 21 Dec 2026 08:00:00 +0000\r\n\
Message-ID: <abc@github.com>\r\n\
List-ID: repo <repo.fingerskier.github.com>\r\n\
List-Unsubscribe: <mailto:unsub@github.com>\r\n\
X-GitHub-Reason: subscribed\r\n\r\n";

    #[test]
    fn parses_headers() {
        let m = Message::from_headers("a", "INBOX", "7", RAW);
        assert_eq!(m.from, "notifications@github.com");
        assert_eq!(m.from_name, "GitHub");
        assert_eq!(m.sender_domain(), "github.com");
        assert_eq!(m.to, vec!["me@example.com"]);
        assert_eq!(m.subject, "[repo] PR merged");
        assert_eq!(m.message_id, "abc@github.com");
        assert_eq!(m.list_id.as_deref(), Some("repo.fingerskier.github.com"));
        assert!(m.list_unsubscribe);
        assert_eq!(m.headers.get("x-github-reason").map(String::as_str), Some("subscribed"));
        assert_eq!(m.date, 1_797_840_000);
        assert_eq!(m.key(), "a/abc@github.com");
    }
}
