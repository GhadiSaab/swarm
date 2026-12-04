//! Multi-account profiles per harness: isolated vendor config/auth directories,
//! CLI login & auth-status helpers, `accounts.toml` persistence, and quota-error detection.
use crate::config::{AccountDef, Config, HarnessDef, Protocol};
use crate::paths;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// File wrapper for `$XDG_DATA_HOME/swarm/accounts.toml`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct AccountsFile {
    #[serde(default)]
    accounts: Vec<AccountDef>,
}

/// Auth / availability status of an account profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AccountStatus {
    Ready,
    NeedsLogin,
    LimitHit,
    Unavailable,
    Unknown,
}

impl AccountStatus {
    pub fn label(&self) -> &'static str {
        match self {
            AccountStatus::Ready => "Ready",
            AccountStatus::NeedsLogin => "Needs login",
            AccountStatus::LimitHit => "Limit hit",
            AccountStatus::Unavailable => "Not installed",
            AccountStatus::Unknown => "Unchecked",
        }
    }
}

/// Summary of an account returned over IPC and shown in CLI / TUI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountInfo {
    pub id: String,
    pub harness: String,
    pub harness_name: String,
    pub name: String,
    pub color: String,
    #[serde(default)]
    pub model: Option<String>,
    pub default: bool,
    pub home: PathBuf,
    pub status: AccountStatus,
    #[serde(default)]
    pub detail: Option<String>,
    /// True when defined in `~/.config/swarm/config.toml` rather than `accounts.toml`.
    #[serde(default)]
    pub from_config: bool,
}

/// Curated desaturated accents for new account profiles when no custom color is given.
const PALETTE: [&str; 6] = ["#6fa8ff", "#6bd19c", "#e5c07b", "#c792ea", "#f0718a", "#56c2d6"];

/// Pick a distinct default color for a new account of `base_harness`.
pub fn pick_color(existing_count: usize, base_color: &str) -> String {
    let c = PALETTE[existing_count % PALETTE.len()];
    if c.eq_ignore_ascii_case(base_color) {
        PALETTE[(existing_count + 1) % PALETTE.len()].to_string()
    } else {
        c.to_string()
    }
}

/// Build a clean slug id from base harness + label: `("codex", "Work")` -> `"codex-work"`.
pub fn make_id(harness: &str, label: &str) -> Result<String> {
    let h = slugify(harness);
    let l = slugify(label);
    if h.is_empty() {
        bail!("invalid harness id");
    }
    if l.is_empty() {
        bail!("account name needs at least one letter or digit");
    }
    if l == h || l.starts_with(&format!("{h}-")) {
        Ok(l)
    } else {
        Ok(format!("{h}-{l}"))
    }
}

/// Build a readable display name: `("Codex", "work")` -> `"Codex · work"`.
pub fn make_display_name(harness_name: &str, label: &str) -> String {
    let trimmed = label.trim();
    if trimmed.to_lowercase().starts_with(&harness_name.to_lowercase()) {
        trimmed.to_string()
    } else {
        format!("{harness_name} · {trimmed}")
    }
}

pub fn slugify(s: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

/// Ensure the isolated account home directory exists with private (`0700`) permissions.
pub fn ensure_account_dir(id: &str) -> Result<PathBuf> {
    let dir = paths::account_dir(id);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

/// Environment variables that isolate `base` harness's auth/config into `home`.
///
/// Verified against each installed CLI:
/// - Codex: `CODEX_HOME=<dir>`
/// - Claude Code: `CLAUDE_CONFIG_DIR=<dir>`
/// - Copilot CLI: `COPILOT_HOME=<dir>`
/// - OpenCode / Antigravity / others: `XDG_CONFIG_HOME=<dir>/config`, `XDG_DATA_HOME=<dir>/data`
pub fn isolation_env(base: &HarnessDef, home: &Path) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let proto = base.effective_protocol();
    let home_s = home.to_string_lossy().into_owned();
    if base.id == "codex" || proto == Protocol::Codex {
        env.insert("CODEX_HOME".into(), home_s);
    } else if base.id == "claude" || proto == Protocol::Claude {
        env.insert("CLAUDE_CONFIG_DIR".into(), home_s);
    } else if base.id == "copilot" {
        env.insert("COPILOT_HOME".into(), home_s);
    } else {
        let cfg = home.join("config");
        let data = home.join("data");
        let _ = std::fs::create_dir_all(&cfg);
        let _ = std::fs::create_dir_all(&data);
        env.insert("XDG_CONFIG_HOME".into(), cfg.to_string_lossy().into_owned());
        env.insert("XDG_DATA_HOME".into(), data.to_string_lossy().into_owned());
    }
    env
}

/// Interactive login command for a base harness (run in a real TTY with `isolation_env`).
pub fn login_command(base: &HarnessDef) -> Option<Vec<String>> {
    let bin = base.command.first()?.clone();
    let proto = base.effective_protocol();
    if base.id == "codex" || proto == Protocol::Codex {
        Some(vec![bin, "login".into()])
    } else if base.id == "claude" || proto == Protocol::Claude {
        Some(vec![bin, "auth".into(), "login".into()])
    } else if base.id == "copilot" {
        Some(vec![bin, "login".into()])
    } else if base.id == "opencode" {
        Some(vec![bin, "auth".into(), "login".into()])
    } else if base.id == "agy" {
        Some(vec![bin])
    } else {
        None
    }
}

/// Run the vendor CLI's interactive login command inside the account's isolated home.
/// Caller must have restored normal terminal mode before calling this.
pub fn run_interactive_login(base: &HarnessDef, account: &AccountDef) -> Result<()> {
    let home = ensure_account_dir(&account.id)?;
    let Some(cmd) = login_command(base) else {
        bail!(
            "no automatic login command for harness `{}`; log in manually with its env pointing to {}",
            base.id,
            home.display()
        );
    };
    let mut env = isolation_env(base, &home);
    for (k, v) in &base.env {
        env.insert(k.clone(), v.clone());
    }
    for (k, v) in &account.env {
        env.insert(k.clone(), v.clone());
    }
    let mut c = Command::new(&cmd[0]);
    c.args(&cmd[1..]);
    if base.id == "claude" || base.effective_protocol() == Protocol::Claude {
        c.env_remove("ANTHROPIC_API_KEY");
    }
    for (k, v) in &env {
        c.env(k, v);
    }
    let status = c.status().with_context(|| format!("running `{}`", cmd.join(" ")))?;
    if !status.success() {
        bail!("`{}` exited with status {status}", cmd.join(" "));
    }
    Ok(())
}

/// Fast non-interactive auth check for an account profile (no tokens spent).
pub fn check_auth(base: &HarnessDef, account: &AccountDef) -> (AccountStatus, Option<String>) {
    let bin = base.command.first().map(String::as_str).unwrap_or("");
    if bin.is_empty() || !crate::daemon::which(bin) {
        return (AccountStatus::Unavailable, Some(format!("command not found: {bin}")));
    }
    let home = paths::account_dir(&account.id);
    if !home.exists() {
        return (AccountStatus::NeedsLogin, Some("not signed in yet".into()));
    }
    let mut env = isolation_env(base, &home);
    for (k, v) in &base.env {
        env.insert(k.clone(), v.clone());
    }
    for (k, v) in &account.env {
        env.insert(k.clone(), v.clone());
    }
    let proto = base.effective_protocol();
    if base.id == "claude" || proto == Protocol::Claude {
        let mut c = Command::new(bin);
        c.args(["auth", "status"]).env_remove("ANTHROPIC_API_KEY");
        for (k, v) in &env {
            c.env(k, v);
        }
        if let Ok(out) = c.output() {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                let logged_in = v.get("loggedIn").and_then(|b| b.as_bool()).unwrap_or(false);
                if logged_in {
                    let who = v
                        .get("email")
                        .and_then(|s| s.as_str())
                        .or_else(|| v.get("subscriptionType").and_then(|s| s.as_str()))
                        .or_else(|| v.get("authMethod").and_then(|s| s.as_str()))
                        .map(str::to_string);
                    return (AccountStatus::Ready, who);
                }
                return (AccountStatus::NeedsLogin, Some("not signed in".into()));
            }
        }
        return (AccountStatus::Unknown, None);
    }
    if base.id == "codex" || proto == Protocol::Codex {
        let mut c = Command::new(bin);
        c.args(["login", "status"]);
        for (k, v) in &env {
            c.env(k, v);
        }
        if let Ok(out) = c.output() {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let lower = combined.to_lowercase();
            if lower.contains("not logged in") {
                return (AccountStatus::NeedsLogin, Some("not signed in".into()));
            }
            if out.status.success() || lower.contains("logged in") {
                let line = combined
                    .lines()
                    .find(|l| l.to_lowercase().contains("logged in"))
                    .map(|s| s.trim().to_string());
                return (AccountStatus::Ready, line);
            }
        }
        return (AccountStatus::Unknown, None);
    }
    if base.id == "copilot" {
        if env.get("COPILOT_GITHUB_TOKEN").is_some_and(|t| !t.trim().is_empty()) {
            return (AccountStatus::Ready, Some("token configured".into()));
        }
        // Check if copilot wrote config/hosts files into COPILOT_HOME
        let has_files = std::fs::read_dir(&home).ok().is_some_and(|mut d| d.next().is_some());
        return if has_files {
            (AccountStatus::Ready, Some("signed in".into()))
        } else {
            (AccountStatus::NeedsLogin, Some("not signed in".into()))
        };
    }
    if base.id == "opencode" {
        let mut c = Command::new(bin);
        c.args(["auth", "list"]);
        for (k, v) in &env {
            c.env(k, v);
        }
        if let Ok(out) = c.output() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if s.is_empty() || s.to_lowercase().contains("no credentials") {
                return (AccountStatus::NeedsLogin, Some("not signed in".into()));
            }
            return (AccountStatus::Ready, Some("signed in".into()));
        }
    }
    // Generic / custom harness (including fake test harnesses):
    // if custom env was provided or files exist inside account_dir, consider ready.
    let has_files = std::fs::read_dir(&home).ok().is_some_and(|mut d| d.next().is_some());
    if has_files || !account.env.is_empty() {
        (AccountStatus::Ready, None)
    } else {
        (AccountStatus::Unknown, Some("run probe or login".into()))
    }
}

/// Detect whether an agent error string indicates a usage / quota / rate-limit exhaustion
/// where failing over to a sibling account of the same harness makes sense.
pub fn is_quota_error(msg: &str) -> bool {
    let m = msg.to_lowercase();
    const PATTERNS: [&str; 13] = [
        "you've hit your limit",
        "hit your limit",
        "usage limit",
        "usage_limit",
        "rate limit",
        "rate_limit",
        "quota exceeded",
        "insufficient_quota",
        "too many requests",
        "credit balance is too low",
        "billing hard limit",
        "status 429",
        "http 429",
    ];
    PATTERNS.iter().any(|p| m.contains(p))
}

/// Read runtime-managed accounts from `$XDG_DATA_HOME/swarm/accounts.toml`.
pub fn load_managed() -> Result<Vec<AccountDef>> {
    load_managed_from(&paths::accounts_file())
}

pub fn load_managed_from(path: &Path) -> Result<Vec<AccountDef>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let parsed: AccountsFile = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok(parsed.accounts)
}

/// Atomically write runtime-managed accounts to `$XDG_DATA_HOME/swarm/accounts.toml`.
pub fn save_managed(accounts: &[AccountDef]) -> Result<()> {
    save_managed_to(&paths::accounts_file(), accounts)
}

pub fn save_managed_to(path: &Path, accounts: &[AccountDef]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let body = toml::to_string_pretty(&AccountsFile { accounts: accounts.to_vec() })?;
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, body).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// Register a new managed account (creating its isolated directory).
pub fn add_account(
    cfg: &Config,
    harness: &str,
    label: &str,
    explicit_id: Option<&str>,
    color: Option<String>,
    model: Option<String>,
    make_default: bool,
    env: BTreeMap<String, String>,
) -> Result<AccountDef> {
    let base = cfg
        .base_harness(harness)
        .ok_or_else(|| anyhow!("unknown base harness `{harness}`"))?;
    let id = match explicit_id {
        Some(raw) => {
            let s = slugify(raw);
            if s.is_empty() {
                bail!("account id `{raw}` must contain letters or digits");
            }
            s
        }
        None => make_id(&base.id, label)?,
    };
    if cfg.base_harness(&id).is_some() {
        bail!("account id `{id}` conflicts with a built-in harness id");
    }
    if cfg.accounts.iter().any(|a| a.id == id) {
        bail!("an account with id `{id}` already exists");
    }
    let mut managed = load_managed()?;
    if make_default {
        for a in &mut managed {
            if a.harness == base.id {
                a.default = false;
            }
        }
    }
    let same_family = cfg.accounts.iter().filter(|a| a.harness == base.id).count();
    let def = AccountDef {
        id: id.clone(),
        harness: base.id.clone(),
        name: make_display_name(&base.name, label),
        color: Some(color.unwrap_or_else(|| pick_color(same_family, &base.color))),
        model: model.filter(|m| !m.trim().is_empty()),
        default: make_default,
        env,
    };
    ensure_account_dir(&def.id)?;
    managed.push(def.clone());
    save_managed(&managed)?;
    Ok(def)
}

/// Remove a managed account by id. Optionally deletes its isolated home directory.
pub fn remove_account(id: &str, purge: bool) -> Result<()> {
    let mut managed = load_managed()?;
    let before = managed.len();
    managed.retain(|a| a.id != id);
    if managed.len() == before {
        bail!("no managed account `{id}` (accounts defined in config.toml must be edited there)");
    }
    save_managed(&managed)?;
    if purge {
        let dir = paths::account_dir(id);
        if dir.exists() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
    Ok(())
}

/// Mark `id` as the default account for its base harness (or clear default if `id` is already default
/// and `toggle` is true).
pub fn set_default_account(id: &str, toggle: bool) -> Result<bool> {
    let mut managed = load_managed()?;
    let target_harness = managed
        .iter()
        .find(|a| a.id == id)
        .map(|a| a.harness.clone())
        .ok_or_else(|| anyhow!("no managed account `{id}`"))?;
    let was_default = managed.iter().find(|a| a.id == id).is_some_and(|a| a.default);
    let next = if toggle { !was_default } else { true };
    for a in &mut managed {
        if a.harness == target_harness {
            a.default = a.id == id && next;
        }
    }
    save_managed(&managed)?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_names() {
        assert_eq!(make_id("codex", "Work").unwrap(), "codex-work");
        assert_eq!(make_id("codex", "codex-perso").unwrap(), "codex-perso");
        assert_eq!(make_display_name("Codex", "work"), "Codex · work");
        assert_eq!(make_display_name("Codex", "Codex Work"), "Codex Work");
    }

    #[test]
    fn quota_error_detection() {
        assert!(is_quota_error("You've hit your limit · resets 5pm"));
        assert!(is_quota_error("Error: rate_limit_exceeded (status 429)"));
        assert!(is_quota_error("insufficient_quota: billing hard limit reached"));
        assert!(!is_quota_error("command not found: codex"));
        assert!(!is_quota_error("syntax error on line 42"));
    }

    #[test]
    fn isolation_env_per_harness() {
        let mk = |id: &str, proto: Option<Protocol>| HarnessDef {
            id: id.into(),
            name: id.into(),
            protocol: proto,
            command: vec![id.into()],
            model: None,
            effort: None,
            models: vec![],
            color: "#ffffff".into(),
            coordinator: true,
            env: BTreeMap::new(),
            base_harness: None,
            host: None,
            remote_dir: None,
            remote_path: None,
            gated_writes: None,
        };
        let dir = PathBuf::from("/tmp/acct-test-iso");
        let e_codex = isolation_env(&mk("codex", Some(Protocol::Codex)), &dir);
        assert_eq!(e_codex.get("CODEX_HOME").map(String::as_str), Some("/tmp/acct-test-iso"));
        let e_claude = isolation_env(&mk("claude", Some(Protocol::Claude)), &dir);
        assert_eq!(e_claude.get("CLAUDE_CONFIG_DIR").map(String::as_str), Some("/tmp/acct-test-iso"));
        let e_copilot = isolation_env(&mk("copilot", Some(Protocol::Acp)), &dir);
        assert_eq!(e_copilot.get("COPILOT_HOME").map(String::as_str), Some("/tmp/acct-test-iso"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
