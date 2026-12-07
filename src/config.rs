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
    /// Native `opencode run --standalone --format json` NDJSON stdio protocol (Paperclip-style).
    #[serde(rename = "opencode")]
    OpenCode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessDef {
    pub id: String,
    pub name: String,
    /// Transport protocol (`acp`, `codex`, `claude`, `opencode`). Defaults to `acp`.
    #[serde(default)]
    pub protocol: Option<Protocol>,
    pub command: Vec<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// optional default reasoning/thinking effort (e.g. "low", "medium", "high", "xhigh", "max"; None = provider default)
    #[serde(default)]
    pub effort: Option<String>,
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
    /// Whether every file write this agent makes goes through a permission request swarm can
    /// answer (so it may be an Active Lead in the real project folder). `None` = known per agent:
    /// native claude / codex, copilot, and the claude ACP adapter do; unknown agents don't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gated_writes: Option<bool>,
}

/// Remote harness definition (stored in `$XDG_DATA_HOME/swarmy/remotes.toml` or `config.toml` `[[remotes]]`).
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

    /// Supported reasoning/thinking effort levels for this provider (shown in the TUI effort picker).
    pub fn supported_efforts(&self) -> Vec<String> {
        let fam = self.family_id().to_lowercase();
        let bin = self
            .command
            .first()
            .and_then(|c| std::path::Path::new(c).file_name())
            .and_then(|f| f.to_str())
            .unwrap_or("")
            .to_lowercase();
        let list: &[&str] = if fam.contains("copilot") || bin.contains("copilot") {
            &["none", "minimal", "low", "medium", "high", "xhigh", "max"]
        } else if fam.contains("codex") || bin.contains("codex") {
            &["low", "medium", "high", "xhigh"]
        } else if fam.contains("agy") || bin.contains("agy") {
            // `agy acp` thought_level config option: low|medium|high|xhigh (no max)
            &["low", "medium", "high", "xhigh"]
        } else if fam.contains("claude") || bin.contains("claude") {
            &["low", "medium", "high", "xhigh", "max"]
        } else {
            &["low", "medium", "high", "max"]
        };
        list.iter().map(|s| (*s).to_string()).collect()
    }

    /// Resolve the transport protocol. If a user overrode `command` to an ACP adapter
    /// binary (`*-acp`, `--acp`, `acp`) without changing `protocol`, honor ACP.
    /// May this agent be an Active Lead (work in the real project folder)? Only when swarm sees
    /// and decides every write: native claude (`can_use_tool`), native codex (read-only sandbox +
    /// approvals), copilot and the claude ACP adapter (they ask before editing).
    pub fn writes_are_gated(&self) -> bool {
        if let Some(g) = self.gated_writes {
            return g;
        }
        match self.effective_protocol() {
            Protocol::Claude | Protocol::Codex => true,
            Protocol::OpenCode => false,
            Protocol::Acp => {
                let bin = self
                    .command
                    .first()
                    .and_then(|c| std::path::Path::new(c).file_name())
                    .and_then(|f| f.to_str())
                    .unwrap_or("");
                matches!(bin, "copilot" | "claude-code-acp" | "claude-agent-acp")
            }
        }
    }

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionPolicy {
    Auto,
    Ask,
}

fn default_max_auto_hops() -> u32 {
    3
}

/// How the project lead (coordinator) works. Toggled live with Shift+Tab on the project screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LeadMode {
    /// Runs in the project repo: reads, runs safe checks (git, gh, builds, tests), and makes small
    /// direct edits to files no active thread owns; delegates parallel / heavy work.
    #[default]
    Active,
    /// Orchestration only: never touches code, runs in a scratch folder, delegates everything.
    Delegate,
}

impl LeadMode {
    pub fn as_str(self) -> &'static str {
        match self {
            LeadMode::Active => "active",
            LeadMode::Delegate => "delegate",
        }
    }
    pub fn parse(s: &str) -> Option<LeadMode> {
        match s.trim().to_ascii_lowercase().as_str() {
            "active" | "active-lead" | "lead" => Some(LeadMode::Active),
            "delegate" | "delegate-mode" => Some(LeadMode::Delegate),
            _ => None,
        }
    }
    pub fn toggled(self) -> LeadMode {
        match self {
            LeadMode::Active => LeadMode::Delegate,
            LeadMode::Delegate => LeadMode::Active,
        }
    }
    /// UI wording.
    pub fn label(self) -> &'static str {
        match self {
            LeadMode::Active => "Active Lead",
            LeadMode::Delegate => "Delegate",
        }
    }
}

/// Where worker threads run by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkspaceMode {
    /// Each editing thread gets its own isolated git worktree (or copy), merged back on Apply.
    #[default]
    Worktree,
    /// All editing threads work directly in the shared project folder together (no worktrees, no Apply).
    Shared,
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
    /// How new projects' leads work (`active` or `delegate`).
    #[serde(default)]
    pub lead_mode: LeadMode,
    /// Where new worker threads work (`worktree` = isolated per thread, `shared` = live project folder).
    #[serde(default)]
    pub workspace_mode: WorkspaceMode,
    /// Characters of a thread's finish report the lead reads inline (the rest via read_thread).
    #[serde(default = "default_report_chars")]
    pub report_chars: usize,
    /// Resume threads that a daemon restart interrupted, automatically (false: a Resume button).
    #[serde(default = "yes_default")]
    pub resume_after_restart: bool,
}

fn yes_default() -> bool {
    true
}

fn default_report_chars() -> usize {
    6000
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
    /// Heavy gitignored dependency/cache folders a git worktree links to the project's own copy
    /// instead of re-creating (re-installing) them per thread.
    pub share_dirs: Vec<String>,
    /// Point cargo builds of every thread of a project at one shared target dir (compiled
    /// dependencies are reused instead of duplicated per worktree; builds take turns on its lock).
    pub share_cargo_target: bool,
    /// When a non-git folder is too large to copy for an editing thread, run the thread read-only
    /// in the real folder (zero-copy) instead of failing.
    pub zero_copy_fallback: bool,
}

impl Default for WorktreeSettings {
    fn default() -> Self {
        Self {
            prune_after_apply: true,
            strip_artifacts_after_hours: 6,
            max_worktrees_gb: 8,
            max_copy_mb: 500,
            share_dirs: vec!["node_modules".into(), ".venv".into(), "venv".into(), "dl".into(), ".gradle".into()],
            share_cargo_target: true,
            zero_copy_fallback: true,
        }
    }
}

/// Runaway-thread guardrails, in tokens a thread processed (0 = off).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BudgetSettings {
    /// Warn (transcript, card, chat) when one thread has processed this many tokens.
    pub warn_tokens: u64,
    /// Pause the thread (interrupt its turn; it waits for a message) at this many tokens.
    /// Each message after a pause allows it this many more.
    pub pause_tokens: u64,
}

impl Default for BudgetSettings {
    fn default() -> Self {
        BudgetSettings { warn_tokens: 2_000_000, pause_tokens: 0 }
    }
}

/// Your prices for estimating cost when a harness reports tokens but no cost (USD per million
/// tokens). `model` matches when it is contained in the model id (first match wins).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelPrice {
    pub model: String,
    pub input: f64,
    #[serde(default)]
    pub cached_input: Option<f64>,
    pub output: f64,
}

impl Config {
    /// Estimated cost of `input` (uncached), `cached`, and `output` tokens on `model`, from the
    /// configured `[[pricing]]` table; `None` when no price is configured for it.
    pub fn estimate_cost(&self, model: Option<&str>, input: u64, cached: u64, output: u64) -> Option<f64> {
        let m = model?.to_lowercase();
        let p = self.pricing.iter().find(|p| !p.model.is_empty() && m.contains(&p.model.to_lowercase()))?;
        let cached_price = p.cached_input.unwrap_or(p.input * 0.1);
        Some((input as f64 * p.input + cached as f64 * cached_price + output as f64 * p.output) / 1_000_000.0)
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
    /// runaway-thread token guardrails
    #[serde(default)]
    pub budget: BudgetSettings,
    /// your model prices, for cost estimates when a harness reports none
    #[serde(default)]
    pub pricing: Vec<ModelPrice>,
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
                let existing =
                    id.as_ref().and_then(|id| b.iter_mut().find(|e| e.get("id").and_then(|i| i.as_str()) == Some(id)));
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
        let mut out: Vec<&HarnessDef> = self.harnesses.iter().filter(|h| h.id != id && h.family_id() == fam).collect();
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
        self.harnesses.retain(|h| h.base_harness.is_none() && !remote_ids.iter().any(|rid| rid == &h.id));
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
                effort: None,
                models: rem.models.clone(),
                color: rem.color.clone(),
                coordinator: rem.coordinator,
                env: rem.env.clone(),
                base_harness: None,
                host: Some(rem.host.clone()),
                remote_dir: rem.remote_dir.clone(),
                remote_path: rem.remote_path.clone(),
                gated_writes: None,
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
                effort: base.effort.clone(),
                models: base.models.clone(),
                color: acct.color.clone().unwrap_or_else(|| base.color.clone()),
                coordinator: base.coordinator,
                env,
                base_harness: Some(base.id.clone()),
                host: base.host.clone(),
                remote_dir: base.remote_dir.clone(),
                remote_path: base.remote_path.clone(),
                gated_writes: base.gated_writes,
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
            "# Swarmy config. Everything below is the built-in default, commented out:\n\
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
        Self::load_with_extras(
            &crate::paths::config_file(),
            &crate::paths::accounts_file(),
            &crate::paths::remotes_file(),
        )
    }

    pub fn load_from(user_file: &std::path::Path) -> Result<Config> {
        let mut base: toml::Value = toml::from_str(DEFAULT_TOML).context("built-in default config is invalid")?;
        if user_file.exists() {
            let text =
                std::fs::read_to_string(user_file).with_context(|| format!("reading {}", user_file.display()))?;
            let over: toml::Value =
                toml::from_str(&text).with_context(|| format!("parsing {}", user_file.display()))?;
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

    /// Persist onboarding / setup wizard preferences into `$XDG_CONFIG_HOME/swarmy/config.toml`
    /// while preserving any existing user sections (such as `[share].relay`, `[[harnesses]]`, etc.).
    pub fn save_setup(
        coordinator: Option<&str>,
        permission_policy: Option<PermissionPolicy>,
        handle: Option<&str>,
    ) -> Result<()> {
        Self::save_setup_to(&crate::paths::config_file(), coordinator, permission_policy, handle)
    }

    pub fn save_setup_to(
        path: &std::path::Path,
        coordinator: Option<&str>,
        permission_policy: Option<PermissionPolicy>,
        handle: Option<&str>,
    ) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut root: toml::map::Map<String, toml::Value> = if path.exists() {
            let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
            toml::from_str(&text).unwrap_or_default()
        } else {
            toml::map::Map::new()
        };

        if coordinator.is_some() || permission_policy.is_some() {
            let entry = root.entry("defaults".to_string()).or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            if !entry.is_table() {
                *entry = toml::Value::Table(toml::map::Map::new());
            }
            if let Some(tbl) = entry.as_table_mut() {
                if let Some(c) = coordinator.map(str::trim).filter(|s| !s.is_empty()) {
                    tbl.insert("coordinator".to_string(), toml::Value::String(c.to_string()));
                }
                if let Some(pp) = permission_policy {
                    let s = match pp {
                        PermissionPolicy::Auto => "auto",
                        PermissionPolicy::Ask => "ask",
                    };
                    tbl.insert("permission_policy".to_string(), toml::Value::String(s.to_string()));
                }
            }
        }

        if let Some(h) = handle.map(|s| s.trim().trim_start_matches('@')).filter(|s| !s.is_empty()) {
            let entry = root.entry("share".to_string()).or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            if !entry.is_table() {
                *entry = toml::Value::Table(toml::map::Map::new());
            }
            if let Some(tbl) = entry.as_table_mut() {
                tbl.insert("handle".to_string(), toml::Value::String(h.to_string()));
            }
        }

        let body = toml::to_string_pretty(&toml::Value::Table(root)).context("serializing swarm config")?;
        let out =
            format!("# Swarmy config — edit anytime or re-run `swarmy setup` (Ctrl+K → Run setup wizard).\n\n{body}");
        std::fs::write(path, out).with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_setup_preserves_existing_settings() {
        let dir = std::env::temp_dir().join(format!("swarm-cfg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        std::fs::write(
            &file,
            "[share]\nmode = \"relay\"\nrelay = \"wss://swarm.example.com\"\n\n[worktrees]\nmax_copy_mb = 900\n",
        )
        .unwrap();

        Config::save_setup_to(&file, Some("codex"), Some(PermissionPolicy::Ask), Some("@alex")).unwrap();
        let cfg = Config::load_from(&file).unwrap();
        assert_eq!(cfg.defaults.coordinator, "codex");
        assert_eq!(cfg.defaults.permission_policy, PermissionPolicy::Ask);
        assert_eq!(cfg.share.handle.as_deref(), Some("alex"));
        assert_eq!(cfg.share.mode.as_deref(), Some("relay"));
        assert_eq!(cfg.share.relay.as_deref(), Some("wss://swarm.example.com"));
        assert_eq!(cfg.worktrees.max_copy_mb, 900);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn supported_efforts_per_provider() {
        let mk = |id: &str, cmd: &str| HarnessDef {
            id: id.into(),
            base_harness: None,
            name: id.into(),
            protocol: None,
            command: vec![cmd.into()],
            env: Default::default(),
            model: None,
            effort: None,
            models: vec![],
            color: "#ffffff".into(),
            coordinator: true,
            host: None,
            remote_dir: None,
            remote_path: None,
            gated_writes: None,
        };
        assert_eq!(mk("claude", "claude").supported_efforts(), vec!["low", "medium", "high", "xhigh", "max"]);
        assert_eq!(mk("codex", "codex").supported_efforts(), vec!["low", "medium", "high", "xhigh"]);
        assert_eq!(
            mk("copilot", "copilot").supported_efforts(),
            vec!["none", "minimal", "low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(mk("agy", "agy").supported_efforts(), vec!["low", "medium", "high", "xhigh"]);
        assert_eq!(mk("opencode", "opencode").supported_efforts(), vec!["low", "medium", "high", "max"]);
    }
}
