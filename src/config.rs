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
}

impl HarnessDef {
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Defaults {
    pub coordinator: String,
    pub finish_policy: FinishPolicy,
    pub permission_policy: PermissionPolicy,
    pub ci_fix_attempts: u32,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub harnesses: Vec<HarnessDef>,
    pub routing_rules: String,
    pub defaults: Defaults,
    #[serde(default)]
    pub acp: AcpSettings,
}

/// Deep-merge `over` into `base`. Tables merge recursively; `harnesses` arrays merge by id.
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
        (Array(b), Array(o)) if key == "harnesses" => {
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
    pub fn harness(&self, id: &str) -> Option<&HarnessDef> {
        self.harnesses.iter().find(|h| h.id == id)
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
        Self::load_from(&crate::paths::config_file())
    }

    pub fn load_from(user_file: &std::path::Path) -> Result<Config> {
        let mut base: toml::Value = toml::from_str(DEFAULT_TOML).context("built-in default config is invalid")?;
        if user_file.exists() {
            let text = std::fs::read_to_string(user_file).with_context(|| format!("reading {}", user_file.display()))?;
            let over: toml::Value = toml::from_str(&text).with_context(|| format!("parsing {}", user_file.display()))?;
            merge(&mut base, over, "");
        }
        base.try_into().context("invalid swarm config")
    }
}
