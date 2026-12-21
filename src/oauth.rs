//! OAuth2 for IMAP (SASL XOAUTH2). You bring your own client registration; mailclerk ships none.
//!
//! - Google: installed-app flow with PKCE and a loopback redirect (Google does not allow the
//!   `https://mail.google.com/` scope on its device flow).
//! - Microsoft 365: device-code flow with `IMAP.AccessAsUser.All`.
//!
//! The refresh token is cached at `<data>/tokens/<account>.json` (mode 0600).

use crate::config::{Account, Auth, Provider, Source};
use crate::paths::{self, Paths};
use crate::secret;
use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

const GOOGLE_AUTH: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_SCOPE: &str = "https://mail.google.com/";
const MS_SCOPE: &str = "https://outlook.office.com/IMAP.AccessAsUser.All offline_access";

#[derive(Debug, Serialize, Deserialize)]
struct Cached {
    refresh_token: String,
    access_token: String,
    expires_at: i64,
}

#[derive(Debug, Deserialize)]
struct TokenResp {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
    error: Option<String>,
    error_description: Option<String>,
}

struct Client<'a> {
    provider: Provider,
    client_id: &'a str,
    secret: Option<String>,
    tenant: &'a str,
}

impl<'a> Client<'a> {
    fn of(account: &'a Account) -> Result<Self> {
        let Source::Imap { auth: Auth::Oauth2 { provider, client_id, client_secret_cmd, tenant }, .. } = &account.source
        else { bail!("account `{}` does not use oauth2", account.name) };
        let secret = client_secret_cmd.as_deref().map(secret::run).transpose()?;
        Ok(Client { provider: *provider, client_id, secret, tenant })
    }

    fn token_url(&self) -> String {
        match self.provider {
            Provider::Google => GOOGLE_TOKEN.into(),
            Provider::Microsoft => format!("https://login.microsoftonline.com/{}/oauth2/v2.0/token", self.tenant),
        }
    }

    fn post(&self, url: &str, form: &[(&str, &str)]) -> Result<TokenResp> {
        let mut form = form.to_vec();
        form.push(("client_id", self.client_id));
        if let Some(s) = &self.secret { form.push(("client_secret", s)); }
        let mut resp = ureq::post(url).config().http_status_as_error(false).build()
            .send_form(form)
            .with_context(|| format!("POST {url}"))?;
        Ok(resp.body_mut().read_json()?)
    }
}

/// Interactive sign-in; caches the refresh token.
pub fn login(account: &Account, paths: &Paths) -> Result<()> {
    let c = Client::of(account)?;
    let resp = match c.provider {
        Provider::Google => google_loopback(&c)?,
        Provider::Microsoft => ms_device_code(&c)?,
    };
    store(account, paths, resp, None)?;
    eprintln!("Signed in; token cached for `{}`.", account.name);
    Ok(())
}

/// A valid access token, refreshing if needed.
pub fn access_token(account: &Account, paths: &Paths) -> Result<String> {
    let path = token_path(account, paths);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("no token for `{}`; run `mailclerk login {}`", account.name, account.name))?;
    let cached: Cached = serde_json::from_str(&text)?;
    if cached.expires_at > now() + 60 {
        return Ok(cached.access_token);
    }
    let c = Client::of(account)?;
    let mut form = vec![("grant_type", "refresh_token"), ("refresh_token", cached.refresh_token.as_str())];
    if c.provider == Provider::Microsoft { form.push(("scope", MS_SCOPE)); }
    let resp = c.post(&c.token_url(), &form)?;
    store(account, paths, resp, Some(cached.refresh_token))
}

fn store(account: &Account, paths: &Paths, r: TokenResp, old_refresh: Option<String>) -> Result<String> {
    if let Some(e) = r.error {
        bail!("token endpoint: {e}: {}", r.error_description.unwrap_or_default());
    }
    let access_token = r.access_token.context("token endpoint returned no access_token")?;
    let refresh_token = r.refresh_token.or(old_refresh)
        .context("no refresh_token returned (Google: revoke and re-consent; Microsoft: include offline_access)")?;
    let cached = Cached { refresh_token, access_token: access_token.clone(), expires_at: now() + r.expires_in.unwrap_or(3600) };
    paths.ensure()?;
    paths::write_private(&token_path(account, paths), serde_json::to_string_pretty(&cached)?.as_bytes())?;
    Ok(access_token)
}

fn token_path(account: &Account, paths: &Paths) -> std::path::PathBuf {
    paths.tokens_dir().join(format!("{}.json", account.name))
}

fn now() -> i64 { chrono::Utc::now().timestamp() }

// ---------- Google: loopback + PKCE ----------

fn google_loopback(c: &Client) -> Result<TokenResp> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let redirect = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    let (verifier, challenge) = pkce();
    let state = random_token();
    let url = google_auth_url(c.client_id, &redirect, &challenge, &state);
    eprintln!("Open this URL in a browser and approve access:\n\n  {url}\n\nWaiting for the redirect on {redirect} ...");

    let (mut stream, _) = listener.accept()?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line)?;
    let query = line.split_whitespace().nth(1).and_then(|p| p.split_once('?')).map(|(_, q)| q).unwrap_or("");
    let params = parse_query(query);
    let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    let body = "mailclerk: you can close this tab.";
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}", body.len())?;

    if get("state") != Some(state.as_str()) { bail!("OAuth state mismatch; try again"); }
    if let Some(e) = get("error") { bail!("authorization refused: {e}"); }
    let code = get("code").ok_or_else(|| anyhow!("redirect had no code"))?;
    c.post(GOOGLE_TOKEN, &[
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", &redirect),
        ("code_verifier", &verifier),
    ])
}

fn google_auth_url(client_id: &str, redirect: &str, challenge: &str, state: &str) -> String {
    let q = [
        ("client_id", client_id), ("redirect_uri", redirect), ("response_type", "code"),
        ("scope", GOOGLE_SCOPE), ("code_challenge", challenge), ("code_challenge_method", "S256"),
        ("access_type", "offline"), ("prompt", "consent"), ("state", state),
    ];
    format!("{GOOGLE_AUTH}?{}", q.iter().map(|(k, v)| format!("{k}={}", enc(v))).collect::<Vec<_>>().join("&"))
}

// ---------- Microsoft: device code ----------

#[derive(Deserialize)]
struct DeviceCode { device_code: String, message: String, interval: Option<u64>, expires_in: u64 }

fn ms_device_code(c: &Client) -> Result<TokenResp> {
    let url = format!("https://login.microsoftonline.com/{}/oauth2/v2.0/devicecode", c.tenant);
    let mut resp = ureq::post(&url).send_form([("client_id", c.client_id), ("scope", MS_SCOPE)])
        .with_context(|| format!("POST {url}"))?;
    let dc: DeviceCode = resp.body_mut().read_json()?;
    eprintln!("{}", dc.message);
    let mut interval = dc.interval.unwrap_or(5);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(dc.expires_in);
    let token_url = c.token_url();
    while std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_secs(interval));
        let r = c.post(&token_url, &[
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("device_code", &dc.device_code),
        ])?;
        match r.error.as_deref() {
            Some("authorization_pending") => continue,
            Some("slow_down") => { interval += 5; continue; }
            _ => return Ok(r),
        }
    }
    bail!("device code expired before sign-in finished")
}

// ---------- helpers ----------

fn random_token() -> String {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).expect("OS randomness");
    B64.encode(b)
}

/// (verifier, S256 challenge)
fn pkce() -> (String, String) {
    let v = random_token();
    let c = B64.encode(Sha256::digest(v.as_bytes()));
    (v, c)
}

fn enc(s: &str) -> String {
    s.bytes().map(|b| match b {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
        _ => format!("%{b:02X}"),
    }).collect()
}

fn dec(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (b[i], hex) {
            (b'+', _) => out.push(b' '),
            (b'%', Some(v)) => { out.push(v); i += 2; }
            (c, _) => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&').filter(|p| !p.is_empty())
        .map(|p| { let (k, v) = p.split_once('=').unwrap_or((p, "")); (dec(k), dec(v)) })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_rfc7636_shape() {
        let (v, c) = pkce();
        assert_eq!(v.len(), 43);
        assert_eq!(c.len(), 43);
        assert_eq!(c, B64.encode(Sha256::digest(v.as_bytes())));
    }

    #[test]
    fn url_encoding_round_trips() {
        let s = "https://mail.google.com/ a+b&c=d%";
        let q = format!("x={}&y=2", enc(s));
        assert_eq!(parse_query(&q), vec![("x".into(), s.into()), ("y".into(), "2".into())]);
    }

    #[test]
    fn google_url_has_pkce_and_offline() {
        let u = google_auth_url("id", "http://127.0.0.1:5", "CH", "ST");
        for part in ["client_id=id", "code_challenge=CH", "code_challenge_method=S256", "access_type=offline",
                     "redirect_uri=http%3A%2F%2F127.0.0.1%3A5", "scope=https%3A%2F%2Fmail.google.com%2F", "state=ST"] {
            assert!(u.contains(part), "{u} missing {part}");
        }
    }
}
