//! Fetching secrets without storing them: run a command (pass, secret-tool, `security`, 1Password
//! CLI...) or read an environment variable.

use anyhow::{bail, Context, Result};
use std::process::Command;

pub fn password(cmd: Option<&str>, env: Option<&str>) -> Result<String> {
    match (cmd, env) {
        (Some(c), _) => run(c),
        (None, Some(v)) => std::env::var(v).with_context(|| format!("environment variable {v} is not set")),
        (None, None) => bail!("auth needs `password_cmd` or `password_env`"),
    }
}

/// Run a shell command and return its first line of output.
pub fn run(cmd: &str) -> Result<String> {
    let (sh, flag) = if cfg!(windows) { ("cmd", "/C") } else { ("sh", "-c") };
    let out = Command::new(sh).args([flag, cmd]).output()
        .with_context(|| format!("running `{cmd}`"))?;
    if !out.status.success() {
        bail!("`{cmd}` failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let s = String::from_utf8(out.stdout)?;
    Ok(s.lines().next().unwrap_or_default().to_string())
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn command_and_env() {
        assert_eq!(super::password(Some("printf 'hunter2\\nrest'"), None).unwrap(), "hunter2");
        std::env::set_var("MAILCLERK_TEST_PW", "pw");
        assert_eq!(super::password(None, Some("MAILCLERK_TEST_PW")).unwrap(), "pw");
        assert!(super::password(None, None).is_err());
        assert!(super::password(Some("exit 3"), None).is_err());
    }
}
