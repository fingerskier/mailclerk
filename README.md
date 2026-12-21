# mailclerk

Rules-first email triage for many IMAP accounts, as one Rust binary.

Plain rules sort the bulk of your mail, fast and explainably. Whatever no rule recognizes lands in a
**review queue**, which an AI assistant (or you) turns into new rules. Over time the queue shrinks
and the rules file becomes a precise description of how you handle mail.

```
sync ──► index ──► rules ──► sort / digest / cleanup
                     ▲  │
      rules apply ───┘  └──► review queue ──► AI proposes rules
```

- **Accounts:** anything with IMAP. Gmail (app password or OAuth), Microsoft 365 (OAuth), Purelymail, Fastmail, Dovecot...
- **Sort:** tag, mark read, move or archive per rule.
- **Digest:** a read list (`now`, `later`, not sorted yet) for the morning and the evening.
- **Cleanup:** a weekly proposal of rule-expired mail to move to trash.
- **Safe by default:** `sync` only reads (IMAP `EXAMINE`, `BODY.PEEK`). Every command that changes a mailbox
  is a dry run unless you pass `--apply`. Nothing is ever deleted: cleanup moves to the account's trash folder.
- **Private:** only headers are fetched and indexed; bodies never leave the server.

## Install

```sh
cargo install --git https://github.com/fingerskier/mailclerk
```

The result is a single self-contained binary (rustls, bundled SQLite; no OpenSSL).

## Quick start

```sh
mailclerk init        # writes config.toml + rules.toml (never overwrites)
mailclerk paths       # shows where everything lives
$EDITOR "$(mailclerk paths | awk '/^config/{print $2}')"
mailclerk accounts
mailclerk sync        # read-only: fetch headers, classify
mailclerk digest      # what to read
mailclerk sort        # what would be tagged/moved (dry run)
mailclerk sort --apply
```

A cron or systemd timer twice a day:

```sh
mailclerk sync && mailclerk sort --apply && mailclerk digest --mark
```

and weekly: `mailclerk cleanup` (review), then `mailclerk cleanup --apply`.

## Where settings live

Nothing is stored in the repo or the working directory.

| What | Linux | macOS | Windows |
|---|---|---|---|
| `config.toml`, `rules.toml` | `~/.config/mailclerk/` | `~/Library/Application Support/mailclerk/` | `%APPDATA%\mailclerk\config\` |
| `index.db`, `tokens/`, `rules-history/` | `~/.local/share/mailclerk/` | `~/Library/Application Support/mailclerk/` | `%APPDATA%\mailclerk\data\` |

`MAILCLERK_HOME=/some/dir` puts both under one directory. `tokens/` and `index.db` are user-only (0600/0700).
Consider `git init` in the config directory: `rules.toml` is meant to evolve, and every applied proposal
also snapshots the previous version into `rules-history/`.

## Accounts

`config.toml` never holds a password. Each account says how to *get* one:

```toml
auth = { method = "password", password_cmd = "pass show mail/purelymail" }   # any command that prints it
auth = { method = "password", password_env = "PURELYMAIL_PASSWORD" }         # or an env var
```

`password_cmd` works with `pass`, `secret-tool lookup ...` (GNOME keyring), `security find-generic-password -w ...`
(macOS Keychain), `op read ...` (1Password CLI), and so on.

Per account you can also set `folders` (default `["INBOX"]`), `archive`, `trash`, `initial_days` (first-sync
window, default 30), `security` (`tls` default, `starttls`, or `plain` for localhost bridges only) and `tags`:

| `tags` | Effect |
|---|---|
| `local` (default) | Tags live only in mailclerk's index. |
| `keyword` | IMAP keywords `mc-<tag>`. Works on servers that allow custom keywords (Dovecot-based hosts such as Purelymail, Fastmail). |
| `gmail` | Gmail labels `mailclerk/<tag>` via `X-GM-LABELS`. |

### Gmail

Simplest: turn on 2-Step Verification, create an [app password](https://myaccount.google.com/apppasswords), and use
`method = "password"`. Set `archive = "[Gmail]/All Mail"`, `trash = "[Gmail]/Trash"`, `tags = "gmail"`.

Or OAuth: create a Google Cloud project, enable the Gmail API, add an OAuth client of type *Desktop app*, then

```toml
auth = { method = "oauth2", provider = "google", client_id = "....apps.googleusercontent.com", client_secret_cmd = "pass show mail/google-client-secret" }
```

and run `mailclerk login <account>`. It prints a URL, listens on a loopback port for the redirect (PKCE), and caches
the refresh token in `tokens/<account>.json`. While the Google app is in *Testing*, add your addresses as test users.

### Microsoft 365

Basic auth is off in Exchange Online, so OAuth is required. In Entra ID, register an app:
*public client* (allow public client flows = yes), delegated permission
`IMAP.AccessAsUser.All` (Office 365 Exchange Online) plus `offline_access`, and grant consent. Then

```toml
host = "outlook.office365.com"
trash = "Deleted Items"
auth = { method = "oauth2", provider = "microsoft", client_id = "<application id>", tenant = "<tenant id or organizations>" }
```

and `mailclerk login <account>` (device-code flow: open the URL it prints, enter the code).
IMAP must also be enabled for the mailbox (Exchange admin center → mailbox → Email apps).

### Purelymail and other IMAP hosts

```toml
[[account]]
name = "private"
kind = "imap"
host = "imap.purelymail.com"
username = "you@yourdomain.com"
tags = "keyword"
auth = { method = "password", password_cmd = "pass show mail/purelymail" }
```

### Local (testing)

`kind = "local"`, `path = "/dir"` reads `/dir/<folder>/*.eml`; moves are file renames. The test suite runs the
whole loop this way.

## Rules

`rules.toml` is an ordered list. All conditions on a rule must match. Patterns are case-insensitive globs
(`*@github.com`) or regexes in slashes (`/\[(ci|build)\]/`). Any condition may be a list (any one matches).

```toml
[[rule]]
name = "github"
note = "Why this rule exists"
from_domain = "github.com"        # also matches subdomains
tags = ["dev"]
read = "later"                    # now | later | skip  (the digest bucket)
archive = true
```

| Conditions | | Actions | |
|---|---|---|---|
| `from` | sender address | `tags` | list, accumulate across rules |
| `from_domain` | sender domain + subdomains | `read` | `now`, `later` (default), `skip` |
| `to` | any To/Cc address | `move` | folder name |
| `subject` | | `archive` | move to the account's archive folder |
| `list_id` | List-Id value | `mark_read` | set `\Seen` |
| `list_unsubscribe` | `true`/`false` | `cleanup_after_days` | weekly cleanup trashes after N days |
| `header` | `{ "x-mailer" = "*mailchimp*" }` | `review` | also send to the review queue |
| `account`, `folder` | | `stop` | default `true`; `false` lets later rules add more |

The first matching rule wins for single values (`read`, `move`, `cleanup_after_days`); `tags` accumulate while
rules have `stop = false`. A rule must have at least one condition (`from = "*"` is an explicit catch-all).
After editing by hand: `mailclerk rules check` then `mailclerk classify`.

## The AI review loop

```sh
mailclerk review --out queue.json           # unmatched + `review = true` mail, headers only
# ask an assistant: "read queue.json and write proposal.toml" (see docs/ai-review.md)
mailclerk rules apply proposal.toml         # preview: rule diff, which messages change, queue size before/after
mailclerk rules apply proposal.toml --write # snapshot old rules to rules-history/, save, reclassify
```

A proposal is TOML with any of:

```toml
insert_before = "newsletters"   # where new rules go (default: the end)
remove = ["old-rule"]

[[rule]]                        # same schema as rules.toml; an existing name is replaced
name = "vendor-quotes"
from_domain = "vendor.example"
read = "now"

[[decision]]                    # pin one tricky message without inventing a rule
key = "work/abc123@vendor.example"
read = "now"
tags = ["followup"]
```

Invalid proposals (bad regex, unknown fields, a rule with no conditions, unknown `remove` targets or keys) are
rejected and nothing is written. Pinned decisions survive later reclassification. `--write` saves
`rules.toml` in canonical form, so TOML comments are dropped; keep explanations in each rule's `note`.

## Status

MVP. Tested offline: rules engine, config, index, the full CLI loop against a local account, and the IMAP
client against a scripted fake server (LOGIN, XOAUTH2, EXAMINE/SEARCH/FETCH, STORE, MOVE, Message-ID lookup).
Not yet run against live Gmail, Microsoft 365 or Purelymail servers, and the OAuth browser/device flows have
not been exercised against Google or Microsoft.

## License

Apache-2.0
