//! Agent transport abstraction: drives one AI coding harness as a child process over
//! either ACP (`acp.rs`) or a native bidirectional NDJSON protocol (`codex.rs`, `claude.rs`).
//! Independent of the daemon so coordinators, threads, and `ctl chat` share one interface.
#![allow(dead_code)]

pub mod acp;
pub mod claude;
pub mod codex;
pub mod common;
pub mod opencode;
pub mod permissions;

pub use common::resolve_model;
pub(crate) use common::{
    build_spawn_command, drop_process_group, fatal_teardown, idle_since, is_auth_text, is_transient_disconnect,
    line_delta, prepare_mcp, tail_suffix, touch_activity, wait_exit, write_ndjson, PermReply,
};
pub(crate) use permissions::is_swarm_tool_name;
pub use permissions::{decide, OwnerCheck, PermRequest, Permissions, POLICY_PREFIX};

use crate::config::{AcpSettings, HarnessDef, Protocol};
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::broadcast;

pub type SessionId = String;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum AgentEvent {
    Text(String),
    Thought(String),
    ToolCall {
        title: String,
        status: String,
    },
    FileEdit {
        path: PathBuf,
        added: u32,
        removed: u32,
    },
    /// Emitted for every permission request. With `Allow` it is already answered.
    Permission {
        id: String,
        title: String,
    },
    /// Token usage / cost reported by the harness (turn delta or session cumulative).
    Usage {
        total_tokens: u64,
        cached_tokens: u64,
        output_tokens: u64,
        cost_usd: f64,
        cumulative: bool,
    },
    /// Size of the agent's live context (input tokens of the latest model request) and, when
    /// known, the model's context window. Unlike `Usage` this is a snapshot, not a running sum.
    Context {
        used: u64,
        window: Option<u64>,
    },
    /// Live resolved model ID reported by the harness (e.g. `claude-sonnet-5-5`).
    ModelResolved(String),
    /// swarm's permission policy refused a tool call. `reason` was (or will be) fed back to the
    /// agent; the daemon uses it to keep the turn going instead of treating it as a user cancel.
    PolicyDenied {
        title: String,
        reason: String,
    },
    /// The harness is retrying a transient provider/API error by itself (e.g. 529 overloaded).
    Retrying {
        attempt: u32,
        message: String,
    },
    /// Non-fatal error inside a turn (timeout, RPC error). Followed by `TurnEnded`.
    Error(String),
    TurnEnded {
        stop_reason: TransportStop,
    },
    Exited {
        error: Option<String>,
    },
}

/// A provider's stop signal. Whether a cancellation came from the user or a policy denial
/// is determined by the daemon, which knows about user interrupts and the turn's refusal events.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum TransportStop {
    Completed(String),
    Cancelled(String),
    TimedOut,
    Failed,
}

impl TransportStop {
    pub fn from_provider(reason: String) -> Self {
        match reason.to_ascii_lowercase().as_str() {
            "cancelled" | "canceled" | "interrupted" | "aborted" => Self::Cancelled(reason),
            "error" | "failed" => Self::Failed,
            "timeout" | "timed_out" => Self::TimedOut,
            _ => Self::Completed(reason),
        }
    }

    pub fn into_wire_reason(self) -> String {
        match self {
            Self::Completed(reason) | Self::Cancelled(reason) => reason,
            Self::TimedOut | Self::Failed => "error".into(),
        }
    }
}

/// One stdio MCP server offered to the agent (coordinators get `swarmy mcp-shim`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct McpServerSpec {
    pub name: String,
    pub command: Vec<String>,
    pub env: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct AgentOptions {
    pub turn_idle_timeout: Duration,
    pub startup_timeout: Duration,
    pub permissions: Permissions,
    /// Switch the session to the agent's read-only mode when it offers one (coordinators
    /// and read-only threads): agents like codex edit inside their cwd without asking.
    pub read_only: bool,
    /// Active Lead file-ownership check for `Permissions::Lead` edits.
    pub owner: Option<OwnerCheck>,
}

impl Default for AgentOptions {
    fn default() -> Self {
        AgentOptions::from_settings(&AcpSettings::default(), Permissions::Allow)
    }
}

impl AgentOptions {
    pub fn from_settings(s: &AcpSettings, permissions: Permissions) -> Self {
        AgentOptions {
            turn_idle_timeout: Duration::from_secs(s.turn_idle_timeout_secs),
            startup_timeout: Duration::from_secs(s.startup_timeout_secs),
            permissions,
            read_only: false,
            owner: None,
        }
    }

    pub fn with_owner(mut self, owner: OwnerCheck) -> Self {
        self.owner = Some(owner);
        self
    }

    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }
}

/// Unified handle to a spawned agent across ACP and native bidirectional JSON/RPC drivers.
pub struct AgentHandle {
    driver: Driver,
}

enum Driver {
    Acp(acp::AcpDriver),
    Codex(codex::CodexDriver),
    Claude(claude::ClaudeDriver),
    OpenCode(opencode::OpenCodeDriver),
}

macro_rules! dispatch {
    ($self:expr, $method:ident ( $($arg:expr),* )) => {
        match &$self.driver {
            Driver::Acp(d) => d.$method($($arg),*),
            Driver::Codex(d) => d.$method($($arg),*),
            Driver::Claude(d) => d.$method($($arg),*),
            Driver::OpenCode(d) => d.$method($($arg),*),
        }
    };
}

macro_rules! dispatch_async {
    ($self:expr, $method:ident ( $($arg:expr),* )) => {
        match &$self.driver {
            Driver::Acp(d) => d.$method($($arg),*).await,
            Driver::Codex(d) => d.$method($($arg),*).await,
            Driver::Claude(d) => d.$method($($arg),*).await,
            Driver::OpenCode(d) => d.$method($($arg),*).await,
        }
    };
}

impl AgentHandle {
    /// Spawn the harness with default options (auto-approve, default timeouts) and initialize it.
    pub async fn spawn(def: &HarnessDef, cwd: &Path, mcp: Vec<McpServerSpec>) -> Result<AgentHandle> {
        Self::spawn_with(def, cwd, mcp, AgentOptions::default()).await
    }

    pub async fn spawn_with(
        def: &HarnessDef,
        cwd: &Path,
        mcp: Vec<McpServerSpec>,
        opts: AgentOptions,
    ) -> Result<AgentHandle> {
        let driver = match def.effective_protocol() {
            Protocol::Acp => Driver::Acp(acp::AcpDriver::spawn_with(def, cwd, mcp, opts).await?),
            Protocol::Codex => Driver::Codex(codex::CodexDriver::spawn_with(def, cwd, mcp, opts).await?),
            Protocol::Claude => Driver::Claude(claude::ClaudeDriver::spawn_with(def, cwd, mcp, opts, None).await?),
            Protocol::OpenCode => {
                Driver::OpenCode(opencode::OpenCodeDriver::spawn_with(def, cwd, mcp, opts, None).await?)
            }
        };
        Ok(AgentHandle { driver })
    }

    /// Spawn and either resume `resume` (if supported and valid) or start a fresh session.
    /// Returns `(handle, fresh)`.
    pub async fn open(
        def: &HarnessDef,
        cwd: &Path,
        mcp: Vec<McpServerSpec>,
        opts: AgentOptions,
        resume: Option<SessionId>,
    ) -> Result<(AgentHandle, bool)> {
        match def.effective_protocol() {
            Protocol::Claude => {
                if let Some(sid) = resume {
                    match claude::ClaudeDriver::spawn_with(def, cwd, mcp.clone(), opts.clone(), Some(sid.clone())).await
                    {
                        Ok(d) => return Ok((AgentHandle { driver: Driver::Claude(d) }, false)),
                        Err(e) => eprintln!("swarm: {}: resuming claude session {sid} failed: {e:#}", def.id),
                    }
                }
                let d = claude::ClaudeDriver::spawn_with(def, cwd, mcp, opts, None).await?;
                Ok((AgentHandle { driver: Driver::Claude(d) }, true))
            }
            Protocol::OpenCode => {
                if let Some(sid) = resume {
                    let d = opencode::OpenCodeDriver::spawn_with(def, cwd, mcp, opts, Some(sid)).await?;
                    return Ok((AgentHandle { driver: Driver::OpenCode(d) }, false));
                }
                let d = opencode::OpenCodeDriver::spawn_with(def, cwd, mcp, opts, None).await?;
                d.new_session().await?;
                Ok((AgentHandle { driver: Driver::OpenCode(d) }, true))
            }
            Protocol::Acp | Protocol::Codex => {
                let agent = Self::spawn_with(def, cwd, mcp, opts).await?;
                let mut fresh = true;
                if let Some(sid) = resume.filter(|_| agent.supports_load()) {
                    match agent.load_session(sid.clone()).await {
                        Ok(()) => fresh = false,
                        Err(e) => eprintln!("swarm: {}: resuming session {sid} failed: {e:#}", def.id),
                    }
                }
                if fresh {
                    agent.new_session().await?;
                }
                Ok((agent, fresh))
            }
        }
    }

    pub fn events(&self) -> broadcast::Receiver<AgentEvent> {
        dispatch!(self, events())
    }
    pub fn supports_load(&self) -> bool {
        dispatch!(self, supports_load())
    }
    pub fn session_id(&self) -> Option<SessionId> {
        dispatch!(self, session_id())
    }
    pub fn harness(&self) -> &HarnessDef {
        dispatch!(self, harness())
    }
    pub fn discovered_models(&self) -> Vec<String> {
        dispatch!(self, discovered_models())
    }
    pub fn active_model(&self) -> Option<String> {
        dispatch!(self, active_model())
    }
    pub fn pid(&self) -> i32 {
        dispatch!(self, pid())
    }
    pub fn has_exited(&self) -> bool {
        dispatch!(self, has_exited())
    }
    pub fn supports_steer(&self) -> bool {
        dispatch!(self, supports_steer())
    }
    /// Refusals reach this harness without their reason (codex says "rejected"), so the daemon
    /// steers the reason in mid-turn. Claude gets it in the deny message; ACP has no channel.
    pub fn denial_needs_steer(&self) -> bool {
        matches!(self.driver, Driver::Codex(_))
    }
    pub fn cancel(&self) {
        dispatch!(self, cancel())
    }
    pub fn respond_permission(&self, id: &str, allow: bool) -> Result<()> {
        dispatch!(self, respond_permission(id, allow))
    }

    pub async fn new_session(&self) -> Result<SessionId> {
        dispatch_async!(self, new_session())
    }
    pub async fn load_session(&self, id: SessionId) -> Result<()> {
        dispatch_async!(self, load_session(id))
    }
    pub async fn prompt(&self, text: String) -> Result<()> {
        dispatch_async!(self, prompt(text))
    }
    pub async fn steer(&self, text: &str) -> Result<()> {
        dispatch_async!(self, steer(text))
    }
    pub async fn shutdown(&self) {
        dispatch_async!(self, shutdown())
    }
}
