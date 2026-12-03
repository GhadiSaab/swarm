use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

const DEFAULT_TOML: &str = include_str!("../assets/config.default.toml");

/// Wire protocol spoken with a harness child process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    /// Agent Client Protocol JSON-RPC over stdio (default for custom harnesses & first-party ACP CLIs).
    #[default]
    Acp,
    /// Native `codex app-server --listen stdio://` NDJSON JSON-RPC.
    Codex,
    /// Native `claude --input-format stream-json --output-format stream-json` NDJSON control protocol.
    Claude,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessDef {
    pub id: String,
    pub name: String,
    /// Transport protocol (`acp`, `codex`, `claude`). Defaults to `acp`.
    #[serde(default)]
    pub protocol: Option<Protocol>,
    pub command: Vec<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// selectable models offered in the TUI model picker (merged with live-discovered models)
    #[serde(default)]
    pub models: Vec<String>,
    /// hex color, e.g. "#d97757"
    pub color: String,
    /// can act as a project coordinator (from the M0 spike)
    #[serde(default)]
    pub coordinator: bool,
    /// extra environment for the spawned agent (e.g. CLAUDE_CODE_EXECUTABLE)
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
    /// When this entry is a materialized account profile, the id of its base harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_harness: Option<String>,
    /// Optional SSH host alias / user@host to run this harness remotely (e.g. "homelab-vpn").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Remote root folder for synced thread workspaces (default: `~/swarm-workspaces`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_dir: Option<String>,
    /// Optional fixed path on the remote host when the repo already lives there (skips sync).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_path: Option<String>,
}

/// Remote harness definition (stored in `$XDG_DATA_HOME/swarm/remotes.toml` or `config.toml` `[[remotes]]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteHarnessDef {
    pub id: String,
    pub name: String,
    pub host: String,
    #[serde(default)]
    pub protocol: Option<Protocol>,
    pub command: Vec<String>,
    #[serde(default)]
    pub remote_dir: Option<String>,
    #[serde(default)]
    pub remote_path: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
    pub color: String,
    #[serde(default)]
    pub coordinator: bool,
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
}

/// Named account profile of a base harness (e.g. `codex-work`, `claude-perso`).
/// Each account gets its own isolated vendor config/auth directory under swarm's data dir.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountDef {
    pub id: String,
    pub harness: String,
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub default: bool,
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
}

impl HarnessDef {
    /// True when this harness executes on a remote server over SSH.
    pub fn is_remote(&self) -> bool {
        self.host.as_deref().is_some_and(|h| !h.trim().is_empty())
    }

    /// The harness family id (base harness for an account profile, or `self.id` for a base harness).
    pub fn family_id(&self) -> &str {
        self.base_harness.as_deref().unwrap_or(&self.id)
    }

    /// Resolve the transport protocol. If a user overrode `command` to an ACP adapter
    /// binary (`*-acp`, `--acp`, `acp`) without changing `protocol`, honor ACP.
    pub fn effective_protocol(&self) -> Protocol {
        let p = self.protocol.unwrap_or(Protocol::Acp);
        if p != Protocol::Acp {
            let bin = self
                .command
                .first()
                .and_then(|c| std::path::Path::new(c).file_name())
                .and_then(|f| f.to_str())
                .unwrap_or("");
            let looks_acp = bin.ends_with("-acp") || self.command.iter().any(|a| a == "--acp" || a == "acp");
            if looks_acp {
                return Protocol::Acp;
            }
        }
        p
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum FinishPolicy {
    Manual,
    MergeRequest,
    LocalCheck { command: String },
}

impl<'de> Deserialize<'de> for FinishPolicy {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Name(String),
            Tagged {
                kind: String,
                #[serde(default)]
                command: Option<String>,
            },
        }
        let (kind, command) = match Raw::deserialize(d)? {
            Raw::Name(n) => (n, None),
            Raw::Tagged { kind, command } => (kind, command),
        };
        match kind.as_str() {
            "manual" => Ok(Self::Manual),
            "merge-request" => Ok(Self::MergeRequest),
            "local-check" => Ok(Self::LocalCheck {
                command: command.ok_or_else(|| serde::de::Error::custom("local-check needs `command`"))?,
            }),
            other => Err(serde::de::Error::custom(format!("unknown finish_policy `{other}`"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionPolicy {
    Auto,
    Ask,
}

fn default_max_auto_hops() -> u32 {
    3
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Defaults {
    pub coordinator: String,
    pub finish_policy: FinishPolicy,
    pub permission_policy: PermissionPolicy,
    pub ci_fix_attempts: u32,
    /// Maximum autonomous coordinator -> thread hops (start_thread / message_thread) triggered by
    /// thread reports or check-ins before pausing for the user (resets on every user message).
    #[serde(default = "default_max_auto_hops")]
    pub max_auto_hops: u32,
}

/// Worktree retention, artifact stripping, and disk budget settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeSettings {
    /// Remove a thread's worktree and merged branch automatically once Apply/Merge succeeds.
    /// The thread's transcript stays in SQLite; messaging it again lazily creates a fresh worktree.
    pub prune_after_apply: bool,
    /// Strip gitignored build outputs (target/, output/, dl/, node_modules/, ...) from idle Done
    /// git worktrees older than this many hours while keeping commits/source diffs intact (0 = off).
    pub strip_artifacts_after_hours: u64,
    /// Automatic disk budget across all worktrees in GB (0 = unlimited).
    pub max_worktrees_gb: u64,
    /// Refuse blind plain-folder copies (non-git projects) larger than this many MB (0 = unlimited).
    pub max_copy_mb: u64,
}

impl Default for WorktreeSettings {
    fn default() -> Self {
        Self {
            prune_after_apply: true,
            strip_artifacts_after_hours: 6,
            max_worktrees_gb: 8,
            max_copy_mb: 500,
        }
    }
}

/// Timeouts for talking to agents over ACP.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AcpSettings {
    /// A turn with no agent activity for this long ends with an error.
    pub turn_idle_timeout_secs: u64,
    /// Limit for initialize / session/new / session/load.
    pub startup_timeout_secs: u64,
}

impl Default for AcpSettings {
    fn default() -> Self {
        Self { turn_idle_timeout_secs: 300, startup_timeout_secs: 60 }
    }
}

/// Default settings for E2EE project sharing (`[share]` in `config.toml`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ShareSettings {
    /// Default hosting mode when starting a share: `"direct"` or `"relay"`.
    /// When omitted, defaults to `"relay"` if `relay` is set, otherwise `"direct"`.
    pub mode: Option<String>,
    /// Default Always-on Relay address (`host:port`, e.g. `my-homelab.ts.net:7433`).
    pub relay: Option<String>,
    /// Default display handle in shared project chats (falls back to `$USER`).
    pub handle: Option<String>,
    /// Default live tool-activity streaming toggle (false = status, changed files & reports only).
    pub share_activity: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// All usable targets: base harnesses + materialized remote harnesses + account profiles.
    pub harnesses: Vec<HarnessDef>,
    /// Named account profiles (from `config.toml` `[[accounts]]` merged with `accounts.toml`).
    #[serde(default)]
    pub accounts: Vec<AccountDef>,
    /// Managed remote harnesses (from `config.toml` `[[remotes]]` merged with `remotes.toml`).
    #[serde(default)]
    pub remotes: Vec<RemoteHarnessDef>,
    /// Globally enabled token-saver mods (empty = Normal mode, zero behavior change).
    #[serde(default)]
    pub mods: Vec<String>,
    /// Ids of accounts originating from `config.toml` (read-only from CLI/TUI).
    #[serde(skip)]
    pub config_account_ids: Vec<String>,
    /// Ids of remotes originating from `config.toml` (read-only from CLI/TUI).
    #[serde(skip)]
    pub config_remote_ids: Vec<String>,
    pub routing_rules: String,
    pub defaults: Defaults,
    #[serde(default)]
    pub acp: AcpSettings,
    #[serde(default)]
    pub worktrees: WorktreeSettings,
    #[serde(default)]
    pub share: ShareSettings,
}

/// Deep-merge `over` into `base`. Tables merge recursively; `harnesses`, `accounts`, `remotes` merge by id.
fn merge(base: &mut toml::Value, over: toml::Value, key: &str) {
    use toml::Value::*;
    match (base, over) {
        (Table(b), Table(o)) => {
            for (k, v) in o {
                match b.get_mut(&k) {
                    Some(bv) => merge(bv, v, &k),
                    None => {
                        b.insert(k, v);
                    }
                }
            }
        }
        (Array(b), Array(o)) if matches!(key, "harnesses" | "accounts" | "remotes") => {
            for item in o {
                let id = item.get("id").and_then(|i| i.as_str()).map(str::to_owned);
                let existing = id
                    .as_ref()
                    .and_then(|id| b.iter_mut().find(|e| e.get("id").and_then(|i| i.as_str()) == Some(id)));
                match existing {
                    Some(e) => merge(e, item, ""),
                    None => b.push(item),
                }
            }
        }
        (b, o) => *b = o,
    }
}

impl Config {
    /// Look up any harness or account profile by id.
    pub fn harness(&self, id: &str) -> Option<&HarnessDef> {
        self.harnesses.iter().find(|h| h.id == id)
    }

    /// Look up a base harness only (not an account profile).
    pub fn base_harness(&self, id: &str) -> Option<&HarnessDef> {
        self.harnesses.iter().find(|h| h.base_harness.is_none() && h.id == id)
    }

    /// All base harnesses (used in "Add account" pickers).
    pub fn base_harnesses(&self) -> Vec<&HarnessDef> {
        self.harnesses.iter().filter(|h| h.base_harness.is_none()).collect()
    }

    /// If `id` is a base harness that has an account marked `default = true`, return that
    /// account's id; otherwise return `id`.
    pub fn resolve_default<'a>(&'a self, id: &'a str) -> &'a str {
        if let Some(a) = self.accounts.iter().find(|a| a.harness == id && a.default) {
            if self.harness(&a.id).is_some() {
                return &a.id;
            }
        }
        id
    }

    /// Sibling profiles in the same base harness family (excluding `id` itself), ordered with
    /// explicit accounts first and default accounts prioritized.
    pub fn siblings(&self, id: &str) -> Vec<&HarnessDef> {
        let Some(cur) = self.harness(id) else { return Vec::new() };
        let fam = cur.family_id();
        let mut out: Vec<&HarnessDef> = self
            .harnesses
            .iter()
            .filter(|h| h.id != id && h.family_id() == fam)
            .collect();
        // Prefer accounts marked default, then other named accounts, then the base harness.
        out.sort_by_key(|h| {
            let is_def = self.accounts.iter().any(|a| a.id == h.id && a.default);
            let is_acct = h.base_harness.is_some();
            (!is_def, !is_acct)
        });
        out
    }

    /// Materialize `self.remotes` and `self.accounts` into first-class `HarnessDef` entries.
    fn materialize_accounts(&mut self) {
        // Strip any previously materialized account profiles or managed remotes before rebuilding.
        let remote_ids: Vec<String> = self.remotes.iter().map(|r| r.id.clone()).collect();
        self.harnesses
            .retain(|h| h.base_harness.is_none() && !remote_ids.iter().any(|rid| rid == &h.id));
        for rem in &self.remotes {
            if self.harnesses.iter().any(|h| h.id == rem.id) {
                continue;
            }
            self.harnesses.push(HarnessDef {
                id: rem.id.clone(),
                name: rem.name.clone(),
                protocol: rem.protocol,
                command: rem.command.clone(),
                model: rem.model.clone(),
                models: rem.models.clone(),
                color: rem.color.clone(),
                coordinator: rem.coordinator,
                env: rem.env.clone(),
                base_harness: None,
                host: Some(rem.host.clone()),
                remote_dir: rem.remote_dir.clone(),
                remote_path: rem.remote_path.clone(),
            });
        }
        let bases = self.harnesses.clone();
        for acct in &self.accounts {
            let Some(base) = bases.iter().find(|b| b.id == acct.harness) else { continue };
            if self.harnesses.iter().any(|h| h.id == acct.id) {
                continue;
            }
            let home = crate::paths::account_dir(&acct.id);
            let mut env = base.env.clone();
            if !base.is_remote() {
                for (k, v) in crate::accounts::isolation_env(base, &home) {
                    env.insert(k, v);
                }
            }
            for (k, v) in &acct.env {
                env.insert(k.clone(), v.clone());
            }
            self.harnesses.push(HarnessDef {
                id: acct.id.clone(),
                name: acct.name.clone(),
                protocol: base.protocol,
                command: base.command.clone(),
                model: acct.model.clone().or_else(|| base.model.clone()),
                models: base.models.clone(),
                color: acct.color.clone().unwrap_or_else(|| base.color.clone()),
                coordinator: base.coordinator,
                env,
                base_harness: Some(base.id.clone()),
                host: base.host.clone(),
                remote_dir: base.remote_dir.clone(),
                remote_path: base.remote_path.clone(),
            });
        }
    }

    /// First run: write a starter config with every default setting commented out (it
    /// documents them without freezing them). Returns true when it wrote one.
    pub fn write_starter() -> Result<bool> {
        let path = crate::paths::config_file();
        if path.exists() {
            return Ok(false);
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut text = String::from(
            "# swarm config. Everything below is the built-in default, commented out:\n\
             # uncomment and change what you want. Harness entries merge by id.\n\n",
        );
        for line in DEFAULT_TOML.lines().skip_while(|l| l.starts_with('#')) {
            if line.trim().is_empty() {
                text.push('\n');
            } else {
                text.push_str("# ");
                text.push_str(line);
                text.push('\n');
            }
        }
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
        Ok(true)
    }

    pub fn load() -> Result<Config> {
        Self::load_with_extras(&crate::paths::config_file(), &crate::paths::accounts_file(), &crate::paths::remotes_file())
    }

    pub fn load_from(user_file: &std::path::Path) -> Result<Config> {
        let mut base: toml::Value = toml::from_str(DEFAULT_TOML).context("built-in default config is invalid")?;
        if user_file.exists() {
            let text = std::fs::read_to_string(user_file).with_context(|| format!("reading {}", user_file.display()))?;
            let over: toml::Value = toml::from_str(&text).with_context(|| format!("parsing {}", user_file.display()))?;
            merge(&mut base, over, "");
        }
        let mut cfg: Config = base.try_into().context("invalid swarm config")?;
        cfg.config_account_ids = cfg.accounts.iter().map(|a| a.id.clone()).collect();
        cfg.config_remote_ids = cfg.remotes.iter().map(|r| r.id.clone()).collect();
        cfg.mods = crate::mods::normalize_ids(&cfg.mods);
        cfg.materialize_accounts();
        Ok(cfg)
    }

    pub fn load_with_extras(
        user_file: &std::path::Path,
        accounts_file: &std::path::Path,
        remotes_file: &std::path::Path,
    ) -> Result<Config> {
        let mut cfg = Self::load_from(user_file)?;
        if let Ok(managed) = crate::accounts::load_managed_from(accounts_file) {
            for a in managed {
                if let Some(slot) = cfg.accounts.iter_mut().find(|x| x.id == a.id) {
                    *slot = a;
                } else {
                    cfg.accounts.push(a);
                }
            }
        }
        if let Ok(managed_rem) = crate::remote::load_managed_from(remotes_file) {
            for r in managed_rem {
                if let Some(slot) = cfg.remotes.iter_mut().find(|x| x.id == r.id) {
                    *slot = r;
                } else {
                    cfg.remotes.push(r);
                }
            }
        }
        if crate::paths::mods_file().exists() {
            cfg.mods = crate::mods::load_managed();
        } else {
            cfg.mods = crate::mods::normalize_ids(&cfg.mods);
        }
        cfg.materialize_accounts();
        Ok(cfg)
    }
}
