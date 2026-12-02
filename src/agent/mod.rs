//! Agent transport abstraction: drives one AI coding harness as a child process over
//! either ACP (`acp.rs`) or a native bidirectional NDJSON protocol (`codex.rs`, `claude.rs`).
//! Independent of the daemon so coordinators, threads, and `ctl chat` share one interface.
#![allow(dead_code)]

pub mod acp;
pub mod claude;
pub mod codex;

use crate::config::{AcpSettings, HarnessDef, Protocol};
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::{broadcast, watch};

pub type SessionId = String;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum AgentEvent {
    Text(String),
    Thought(String),
    ToolCall { title: String, status: String },
    FileEdit { path: PathBuf, added: u32, removed: u32 },
    /// Emitted for every permission request. With `Allow` it is already answered.
    Permission { id: String, title: String },
    /// Non-fatal error inside a turn (timeout, RPC error). Followed by `TurnEnded`.
    Error(String),
    TurnEnded { stop_reason: String },
    Exited { error: Option<String> },
}

/// One stdio MCP server offered to the agent (coordinators get `swarm mcp-shim`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct McpServerSpec {
    pub name: String,
    pub command: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// The tools `swarm mcp-shim` serves to coordinators.
pub const SWARM_TOOLS: &[&str] = &[
    "start_thread",
    "message_thread",
    "list_threads",
    "read_thread",
    "stop_thread",
    "update_memory",
    "rename_project",
    "mark_needs_you",
];

/// Exact match against `SWARM_TOOLS` (optionally prefixed with `mcp__swarm__`, `mcp_swarm_`, `swarm-`, `swarm_`).
pub(crate) fn is_swarm_tool_name(name: &str) -> bool {
    let t = name.trim().to_lowercase();
    const PREFIXES: &[&str] = &["mcp__swarm__", "mcp_swarm_", "swarm-", "swarm_", "swarm.", ""];
    for tool in SWARM_TOOLS {
        for p in PREFIXES {
            if t == format!("{p}{tool}") {
                return true;
            }
        }
    }
    false
}

/// How an ACP harness names a call of swarm's MCP tool `tool`, if `title` is one:
/// claude `mcp__swarm__<tool>`, copilot `swarm-<tool>` or the bare `<tool>`, agy
/// `Run mcp_swarm_<tool>`, others `swarm_<tool>`. ("Run " is accepted only in front of
/// an MCP-qualified name, never before a bare tool name.) Returns `Some(true)` when the title is exactly that name, `Some(false)`
/// when the name is followed by details (e.g. `mcp__swarm__start_thread (MCP)`), `None`
/// when the title is something else (a command or file that merely mentions a tool).
fn swarm_tool_title(title: &str) -> Option<bool> {
    let t = title.trim().to_lowercase();
    const ALL: &[&str] = &["mcp__swarm__", "mcp_swarm_", "swarm-", "swarm_", "swarm.", ""];
    const QUALIFIED: &[&str] = &["mcp__swarm__", "mcp_swarm_"];
    let (t, prefixes) = match t.strip_prefix("run ") {
        Some(rest) => (rest.to_string(), QUALIFIED),
        None => (t, ALL),
    };
    for tool in SWARM_TOOLS {
        for prefix in prefixes {
            let name = format!("{prefix}{tool}");
            let Some(rest) = t.strip_prefix(&name) else { continue };
            if rest.is_empty() {
                return Some(true);
            }
            // the name must end there: `start_threads.md` or `start_thread/x` are not calls
            if rest.starts_with('(') || rest.starts_with(" (") || rest.starts_with(": ") {
                return Some(false);
            }
        }
    }
    None
}

/// Permission policy of the coordinator (ruling G): calls of swarm's own MCP tools
/// and read-only tools pass; edits, deletes, moves and commands are rejected. A title
/// counts as a swarm tool call only when it starts with the tool's MCP name.
pub fn coordinator_allows(kind: Option<&str>, title: &str) -> bool {
    match kind {
        Some("edit" | "delete" | "move") => false,
        // a command is allowed only when the "command" is exactly a swarm tool call
        Some("execute") => swarm_tool_title(title) == Some(true),
        Some("read" | "search" | "think" | "fetch") => true,
        _ => swarm_tool_title(title).is_some(),
    }
}

/// How permission requests from the agent are answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permissions {
    /// "allow" immediately (threads, `ctl chat`).
    Allow,
    /// "reject" immediately.
    Deny,
    /// The coordinator: allow swarm's own MCP tools and read-only tools, reject
    /// everything else (edits, commands); see `coordinator_allows`.
    Coordinator,
    /// keep the request pending until `respond_permission`.
    Ask,
}

#[derive(Debug, Clone)]
pub struct AgentOptions {
    pub turn_idle_timeout: Duration,
    pub startup_timeout: Duration,
    pub permissions: Permissions,
    /// switch the session to the agent's read-only mode when it offers one (coordinators
    /// and read-only threads): agents like codex edit inside their cwd without asking
    pub read_only: bool,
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
        }
    }

    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }
}

/// Lines added / removed between two texts after trimming the common prefix and suffix.
pub(crate) fn line_delta(old: &str, new: &str) -> (u32, u32) {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let pre = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..].iter().rev().zip(b[pre..].iter().rev()).take_while(|(x, y)| x == y).count();
    ((b.len() - pre - suf) as u32, (a.len() - pre - suf) as u32)
}

/// Unmistakable auth failure phrases matched on whole words.
pub(crate) fn is_auth_text(t: &str) -> bool {
    const PHRASES: &[&str] = &[
        "authentication required",
        "auth required",
        "not authenticated",
        "unauthenticated",
        "unauthorized",
        "not logged in",
        "please log in",
        "please login",
        "invalid api key",
        "invalid credentials",
        "missing credentials",
    ];
    let words: Vec<String> = t
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    let norm = format!(" {} ", words.join(" "));
    PHRASES.iter().any(|p| norm.contains(&format!(" {p} ")))
}

pub(crate) async fn wait_exit(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|v| *v).await;
}

pub(crate) fn tail_suffix(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() {
        String::new()
    } else {
        format!(": {s}")
    }
}

static REMOTE_MCP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// If `def` targets a remote SSH host and `mcp` is non-empty, allocate a remote socket path
/// for reverse forwarding (`ssh -R`) and rewrite the MCP server commands to run remotely.
pub(crate) fn prepare_mcp(def: &HarnessDef, mcp: Vec<McpServerSpec>) -> (Vec<McpServerSpec>, Option<String>) {
    if def.is_remote() && !mcp.is_empty() {
        let seq = REMOTE_MCP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let rsock = format!("/tmp/swarm-mcp-{}-{seq}.sock", std::process::id());
        let rewritten = crate::remote::rewrite_mcp_for_remote(&mcp, &rsock);
        (rewritten, Some(rsock))
    } else {
        (mcp, None)
    }
}

/// Build the `tokio::process::Command` for either a local harness or a remote SSH harness.
pub(crate) fn build_spawn_command(
    def: &HarnessDef,
    cwd: &Path,
    prog: &str,
    args: &[String],
    extra_env: &std::collections::BTreeMap<String, String>,
    remove_env: &[&str],
    remote_mcp_sock: Option<&str>,
) -> tokio::process::Command {
    let mut env = def.env.clone();
    for (k, v) in extra_env {
        env.insert(k.clone(), v.clone());
    }
    let mut cmd = if let Some(host) = def.host.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
        let local_sock = crate::paths::socket();
        let rev = remote_mcp_sock.map(|rs| (rs, local_sock.as_path()));
        crate::remote::build_remote_tokio_command(host, &cwd.to_string_lossy(), prog, args, &env, remove_env, rev)
    } else {
        let mut c = tokio::process::Command::new(prog);
        c.args(args).current_dir(cwd);
        for k in remove_env {
            c.env_remove(k);
        }
        c.envs(&env);
        c
    };
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    cmd
}

/// Unified handle to a spawned agent across ACP and native bidirectional JSON/RPC drivers.
pub struct AgentHandle {
    driver: Driver,
}

enum Driver {
    Acp(acp::AcpDriver),
    Codex(codex::CodexDriver),
    Claude(claude::ClaudeDriver),
}

impl AgentHandle {
    /// Spawn the harness with default options (auto-approve, default timeouts) and initialize it.
    pub async fn spawn(def: &HarnessDef, cwd: &Path, mcp: Vec<McpServerSpec>) -> Result<AgentHandle> {
        Self::spawn_with(def, cwd, mcp, AgentOptions::default()).await
    }

    pub async fn spawn_with(def: &HarnessDef, cwd: &Path, mcp: Vec<McpServerSpec>, opts: AgentOptions) -> Result<AgentHandle> {
        let driver = match def.effective_protocol() {
            Protocol::Acp => Driver::Acp(acp::AcpDriver::spawn_with(def, cwd, mcp, opts).await?),
            Protocol::Codex => Driver::Codex(codex::CodexDriver::spawn_with(def, cwd, mcp, opts).await?),
            Protocol::Claude => Driver::Claude(claude::ClaudeDriver::spawn_with(def, cwd, mcp, opts, None).await?),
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
                    match claude::ClaudeDriver::spawn_with(def, cwd, mcp.clone(), opts.clone(), Some(sid.clone())).await {
                        Ok(d) => return Ok((AgentHandle { driver: Driver::Claude(d) }, false)),
                        Err(e) => eprintln!("swarm: {}: resuming claude session {sid} failed: {e:#}", def.id),
                    }
                }
                let d = claude::ClaudeDriver::spawn_with(def, cwd, mcp, opts, None).await?;
                Ok((AgentHandle { driver: Driver::Claude(d) }, true))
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
        match &self.driver {
            Driver::Acp(d) => d.events(),
            Driver::Codex(d) => d.events(),
            Driver::Claude(d) => d.events(),
        }
    }

    pub fn supports_load(&self) -> bool {
        match &self.driver {
            Driver::Acp(d) => d.supports_load(),
            Driver::Codex(d) => d.supports_load(),
            Driver::Claude(d) => d.supports_load(),
        }
    }

    pub fn session_id(&self) -> Option<SessionId> {
        match &self.driver {
            Driver::Acp(d) => d.session_id(),
            Driver::Codex(d) => d.session_id(),
            Driver::Claude(d) => d.session_id(),
        }
    }

    pub fn harness(&self) -> &HarnessDef {
        match &self.driver {
            Driver::Acp(d) => d.harness(),
            Driver::Codex(d) => d.harness(),
            Driver::Claude(d) => d.harness(),
        }
    }

    pub fn discovered_models(&self) -> Vec<String> {
        match &self.driver {
            Driver::Acp(d) => d.discovered_models(),
            Driver::Codex(d) => d.discovered_models(),
            Driver::Claude(d) => d.discovered_models(),
        }
    }

    pub fn pid(&self) -> i32 {
        match &self.driver {
            Driver::Acp(d) => d.pid(),
            Driver::Codex(d) => d.pid(),
            Driver::Claude(d) => d.pid(),
        }
    }

    pub fn has_exited(&self) -> bool {
        match &self.driver {
            Driver::Acp(d) => d.has_exited(),
            Driver::Codex(d) => d.has_exited(),
            Driver::Claude(d) => d.has_exited(),
        }
    }

    pub async fn new_session(&self) -> Result<SessionId> {
        match &self.driver {
            Driver::Acp(d) => d.new_session().await,
            Driver::Codex(d) => d.new_session().await,
            Driver::Claude(d) => d.new_session().await,
        }
    }

    pub async fn load_session(&self, id: SessionId) -> Result<()> {
        match &self.driver {
            Driver::Acp(d) => d.load_session(id).await,
            Driver::Codex(d) => d.load_session(id).await,
            Driver::Claude(d) => d.load_session(id).await,
        }
    }

    pub async fn prompt(&self, text: String) -> Result<()> {
        match &self.driver {
            Driver::Acp(d) => d.prompt(text).await,
            Driver::Codex(d) => d.prompt(text).await,
            Driver::Claude(d) => d.prompt(text).await,
        }
    }

    pub fn cancel(&self) {
        match &self.driver {
            Driver::Acp(d) => d.cancel(),
            Driver::Codex(d) => d.cancel(),
            Driver::Claude(d) => d.cancel(),
        }
    }

    pub fn respond_permission(&self, id: &str, allow: bool) -> Result<()> {
        match &self.driver {
            Driver::Acp(d) => d.respond_permission(id, allow),
            Driver::Codex(d) => d.respond_permission(id, allow),
            Driver::Claude(d) => d.respond_permission(id, allow),
        }
    }

    pub async fn shutdown(&self) {
        match &self.driver {
            Driver::Acp(d) => d.shutdown().await,
            Driver::Codex(d) => d.shutdown().await,
            Driver::Claude(d) => d.shutdown().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_text_whole_words() {
        assert!(is_auth_text("Authentication required: run `x login` first"));
        assert!(is_auth_text("You are not logged in."));
        assert!(is_auth_text("401 Unauthorized"));
        assert!(!is_auth_text("Internal error: unknown author field"));
        assert!(!is_auth_text("could not read src/auth/login.ts"));
        assert!(!is_auth_text("credentials.json not found"));
    }

    #[test]
    fn coordinator_policy() {
        assert!(coordinator_allows(Some("other"), "mcp__swarm__start_thread"));
        assert!(coordinator_allows(None, "swarm-rename_project"));
        assert!(coordinator_allows(Some("read"), "Read README.md"));
        assert!(coordinator_allows(Some("search"), "grep foo"));
        assert!(!coordinator_allows(Some("edit"), "Write x.txt"));
        assert!(!coordinator_allows(Some("execute"), "touch x.txt"));
        assert!(!coordinator_allows(None, "Write x.txt"));
        assert!(coordinator_allows(None, "mcp__swarm__read_thread (MCP)"));
        assert!(coordinator_allows(Some("other"), "swarm_list_threads"));
        assert!(coordinator_allows(Some("execute"), "mcp__swarm__start_thread"));
        // titles that merely mention a tool name
        assert!(!coordinator_allows(Some("execute"), "sed -i s/read_thread/x/ src/foo.rs"));
        assert!(!coordinator_allows(Some("execute"), "grep -rl start_thread . | xargs rm"));
        assert!(!coordinator_allows(Some("edit"), "Write notes_on_list_threads.md"));
        assert!(!coordinator_allows(None, "Write notes_on_list_threads.md"));
        assert!(!coordinator_allows(None, "rm -rf start_thread"));
        assert!(!coordinator_allows(None, "start_threads.sh"));
        assert!(!coordinator_allows(Some("execute"), "start_thread && rm -rf ."));
        assert!(!coordinator_allows(None, "start_thread && rm -rf ."));
        assert!(!coordinator_allows(Some("other"), "mcp__swarm__start_thread; rm x"));
        // edits are rejected even under a swarm tool name
        assert!(!coordinator_allows(Some("edit"), "mcp__swarm__update_memory"));
        assert!(!coordinator_allows(Some("delete"), "swarm-stop_thread"));
        assert!(!coordinator_allows(Some("move"), "rename_project"));
        // agy: "Run mcp_swarm_<tool>" (seen 2026-12-01, Antigravity 1.5.21)
        assert!(coordinator_allows(Some("execute"), "Run mcp_swarm_start_thread"));
        assert!(coordinator_allows(None, "Run mcp_swarm_rename_project"));
        assert!(coordinator_allows(Some("other"), "mcp_swarm_list_threads"));
        assert!(!coordinator_allows(Some("execute"), "Run start_thread"));
        assert!(!coordinator_allows(None, "Run start_thread"));
        assert!(!coordinator_allows(Some("execute"), "Run mcp_swarm_start_thread && rm -rf ."));
        assert!(!coordinator_allows(Some("execute"), "Run rm -rf mcp_swarm_start_thread"));
        assert!(!coordinator_allows(Some("execute"), "Run mcp_swarm_start_threads.sh"));
        assert!(!coordinator_allows(Some("edit"), "Run mcp_swarm_update_memory"));
    }

    #[test]
    fn delta() {
        assert_eq!(line_delta("", "a\nb\n"), (2, 0));
        assert_eq!(line_delta("a\nb\nc", "a\nx\nc"), (1, 1));
        assert_eq!(line_delta("a\nb", "a\nb"), (0, 0));
    }

    #[test]
    fn protocol_fallback_for_acp_overrides() {
        let mut h = HarnessDef {
            id: "codex".into(),
            name: "Codex".into(),
            protocol: Some(Protocol::Codex),
            command: vec!["codex".into(), "app-server".into()],
            model: None,
            models: vec![],
            color: "#000000".into(),
            coordinator: true,
            env: Default::default(),
            base_harness: None,
            host: None,
            remote_dir: None,
            remote_path: None,
        };
        assert_eq!(h.effective_protocol(), Protocol::Codex);
        h.command = vec!["codex-acp".into()];
        assert_eq!(h.effective_protocol(), Protocol::Acp);
        h.protocol = Some(Protocol::Claude);
        h.command = vec!["claude-code-acp".into()];
        assert_eq!(h.effective_protocol(), Protocol::Acp);
    }
}
