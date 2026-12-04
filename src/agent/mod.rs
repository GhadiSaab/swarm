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
    /// Token usage / cost reported by the harness (turn delta or session cumulative).
    Usage { total_tokens: u64, cached_tokens: u64, output_tokens: u64, cost_usd: f64, cumulative: bool },
    /// Size of the agent's live context (input tokens of the latest model request) and, when
    /// known, the model's context window. Unlike `Usage` this is a snapshot, not a running sum.
    Context { used: u64, window: Option<u64> },
    /// Live resolved model ID reported by the harness (e.g. `claude-sonnet-5-5`).
    ModelResolved(String),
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
    "diff_thread",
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

/// Permission policy of the coordinator (ruling G): calls of swarm's own MCP tools,
/// read-only tools, and strictly verified read-only inspection commands pass; edits,
/// deletes, moves, and mutating commands are rejected.
pub fn coordinator_allows(kind: Option<&str>, title: &str) -> bool {
    match kind {
        Some("edit" | "delete" | "move") => false,
        Some("execute") => swarm_tool_title(title) == Some(true) || is_safe_readonly_command(title),
        Some("read" | "search" | "think" | "fetch") => true,
        _ => swarm_tool_title(title).is_some(),
    }
}

/// Permission policy for read-only (`Kind::Direct`) research threads: strictly rejects
/// edits, deletes, moves, and mutating commands, while allowing read-only tools, swarm
/// peer tools, and strictly verified read-only shell commands (e.g. `gh issue view`,
/// `git log`, `find ... | sort`).
pub fn readonly_allows(kind: Option<&str>, title: &str) -> bool {
    match kind {
        Some("edit" | "delete" | "move") => false,
        Some("execute") => swarm_tool_title(title) == Some(true) || is_safe_readonly_command(title),
        Some("read" | "search" | "think" | "fetch") => true,
        _ => swarm_tool_title(title).is_some(),
    }
}

/// Split a shell command into pipeline / `&&`-chained segments (`|`, `&&`), rejecting
/// dangerous syntax: newlines, redirections (`<`, `>`), `;`, `||`, background `&`,
/// subshells (`(...)`, `$(...)`, backticks), and unclosed quotes.
fn split_safe_pipeline(cmd: &str) -> Option<Vec<Vec<String>>> {
    let cmd = cmd.trim();
    if cmd.is_empty() || cmd.contains('\n') || cmd.contains('\r') || cmd.contains('\0') {
        return None;
    }
    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = cmd.chars().peekable();

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
            continue;
        }
        if in_double {
            match c {
                '"' => in_double = false,
                '`' => return None,
                '$' if matches!(chars.peek(), Some('(' | '{')) => return None,
                '\\' => {
                    let next = chars.next()?;
                    cur.push(next);
                }
                _ => cur.push(c),
            }
            continue;
        }
        match c {
            '\'' => {
                in_single = true;
                in_word = true;
            }
            '"' => {
                in_double = true;
                in_word = true;
            }
            '\\' => {
                let next = chars.next()?;
                cur.push(next);
                in_word = true;
            }
            '|' => {
                if chars.peek() == Some(&'|') {
                    return None; // `||` chaining
                }
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
                if words.is_empty() {
                    return None;
                }
                segments.push(std::mem::take(&mut words));
            }
            '&' => {
                if chars.peek() != Some(&'&') {
                    return None; // background `&`
                }
                chars.next(); // consume second `&`
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
                if words.is_empty() {
                    return None;
                }
                segments.push(std::mem::take(&mut words));
            }
            ';' | '>' | '<' | '`' | '(' | ')' | '{' | '}' => return None,
            '$' if matches!(chars.peek(), Some('(' | '{')) => return None,
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            _ => {
                cur.push(c);
                in_word = true;
            }
        }
    }
    if in_single || in_double {
        return None;
    }
    if in_word {
        words.push(cur);
    }
    if words.is_empty() {
        return None;
    }
    segments.push(words);
    Some(segments)
}

fn is_safe_readonly_segment(words: &[String]) -> bool {
    // Allow transparent `rtk <readonly-cmd>` prefix when the RTK mod is used on read-only threads.
    let words = if words.first().map(String::as_str) == Some("rtk") && words.len() > 1 {
        &words[1..]
    } else {
        words
    };
    let Some((prog, args)) = words.split_first() else { return false };
    // Never allow path-qualified executables like `./script` or `/tmp/x`.
    if prog.contains('/') {
        return false;
    }
    match prog.as_str() {
        "ls" | "tree" | "pwd" | "wc" | "head" | "tail" | "cat" | "nl" | "cut" | "tr" | "stat"
        | "file" | "basename" | "dirname" | "realpath" | "readlink" | "which" | "uname" | "du"
        | "df" | "rev" | "column" | "rg" | "grep" | "egrep" | "fgrep" | "ag" | "fd" | "jq"
        | "echo" => true,
        "printf" => !args.iter().any(|a| a == "-v" || a.starts_with("-v")),
        "cd" => args.len() <= 2 && args.iter().filter(|a| *a != "--").count() <= 1,
        "sort" => !args.iter().any(|a| a == "-o" || a.starts_with("-o") || a == "--output" || a.starts_with("--output=")),
        "uniq" => {
            // `uniq INPUT OUTPUT` writes OUTPUT; allow at most 1 positional argument.
            let positional = args.iter().filter(|a| !a.starts_with('-')).count();
            positional <= 1
        }
        "find" => !args.iter().any(|a| {
            matches!(
                a.as_str(),
                "-exec" | "-execdir" | "-ok" | "-okdir" | "-delete" | "-fprint" | "-fprint0" | "-fprintf" | "-fls"
            )
        }),
        "sed" => {
            // Only allow `sed -n '<range>p' [files...]` (no `-i`, no `-f`, no write/exec commands).
            let mut has_n = false;
            let mut rest = Vec::new();
            for a in args {
                match a.as_str() {
                    "-n" | "--quiet" | "--silent" => has_n = true,
                    s if s.starts_with('-') => return false,
                    _ => rest.push(a.as_str()),
                }
            }
            if !has_n || rest.is_empty() {
                return false;
            }
            let script = rest[0];
            !script.is_empty()
                && script.chars().all(|c| c.is_ascii_digit() || matches!(c, ',' | '$' | ';' | 'p' | 'q' | '=' | ' '))
        }
        "git" => {
            let mut i = 0;
            while i < args.len() {
                match args[i].as_str() {
                    "-C" => i += 2,
                    "--no-pager" | "-P" => i += 1,
                    s if s.starts_with('-') => return false, // blocks `-c core.pager=...` etc.
                    _ => break,
                }
            }
            let Some(sub) = args.get(i).map(String::as_str) else { return false };
            let sub_args = &args[i + 1..];
            match sub {
                "status" | "log" | "diff" | "show" | "rev-parse" | "ls-files" | "ls-tree"
                | "cat-file" | "describe" | "shortlog" | "blame" | "grep" | "merge-base"
                | "rev-list" | "name-rev" | "check-ignore" | "ls-remote" | "for-each-ref"
                | "show-ref" => true,
                "branch" => sub_args.iter().all(|a| {
                    matches!(
                        a.as_str(),
                        "-a" | "--all"
                            | "-r"
                            | "--remotes"
                            | "-l"
                            | "--list"
                            | "-v"
                            | "-vv"
                            | "--verbose"
                            | "--show-current"
                            | "--merged"
                            | "--no-merged"
                    ) || a.starts_with("--format=")
                        || a.starts_with("--sort=")
                }),
                "tag" => sub_args.is_empty() || matches!(sub_args.first().map(String::as_str), Some("-l" | "--list")),
                "remote" => {
                    sub_args.is_empty()
                        || matches!(sub_args.first().map(String::as_str), Some("-v" | "--verbose" | "show" | "get-url"))
                }
                _ => false,
            }
        }
        "gh" => match args.first().map(String::as_str) {
            Some("status" | "search") => true,
            Some("issue") => matches!(args.get(1).map(String::as_str), Some("view" | "list" | "status")),
            Some("pr") => matches!(args.get(1).map(String::as_str), Some("view" | "list" | "status" | "diff" | "checks")),
            Some("repo" | "release" | "run" | "workflow") => {
                matches!(args.get(1).map(String::as_str), Some("view" | "list"))
            }
            _ => false,
        },
        "cargo" => matches!(args.first().map(String::as_str), Some("metadata" | "tree" | "pkgid")),
        _ => false,
    }
}

/// Strictly check whether a shell command string consists solely of safe read-only inspection
/// commands (optionally piped together) with no redirections, mutations, or command chaining.
/// Also unwraps a single outer shell invocation like `/bin/zsh -lc 'git log -n 5'`.
pub fn is_safe_readonly_command(cmd: &str) -> bool {
    let Some(segments) = split_safe_pipeline(cmd) else {
        return false;
    };
    if segments.len() == 1 && segments[0].len() == 3 {
        let shell = segments[0][0].rsplit('/').next().unwrap_or("");
        if matches!(shell, "sh" | "bash" | "zsh" | "dash") && matches!(segments[0][1].as_str(), "-c" | "-lc") {
            let Some(inner) = split_safe_pipeline(&segments[0][2]) else {
                return false;
            };
            return inner.iter().all(|seg| is_safe_readonly_segment(seg));
        }
    }
    segments.iter().all(|seg| is_safe_readonly_segment(seg))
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
    /// Read-only research thread (`Kind::Direct`): allow read-only tools, swarm peer
    /// tools, and strictly verified read-only shell commands; see `readonly_allows`.
    ReadOnly,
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

/// Resolve a requested model name against known model IDs:
/// 1. Exact match (case-sensitive, then case-insensitive)
/// 2. Unique sorted alphanumeric token match (e.g. `gemini-neon-4` -> `gemini-4-neon`)
pub fn resolve_model(requested: &str, available: &[String]) -> Option<String> {
    let q = requested.trim();
    if q.is_empty() || available.is_empty() {
        return None;
    }
    if let Some(m) = available.iter().find(|m| m.as_str() == q) {
        return Some(m.clone());
    }
    let ql = q.to_lowercase();
    if let Some(m) = available.iter().find(|m| m.to_lowercase() == ql) {
        return Some(m.clone());
    }
    let tokens = |s: &str| {
        let mut t: Vec<String> = s
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect();
        t.sort();
        t
    };
    let qt = tokens(q);
    if qt.is_empty() {
        return None;
    }
    let mut matches = available.iter().filter(|m| tokens(m) == qt);
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(first.clone())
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

/// True when an agent error looks like a transient connection/network/server drop or
/// unexpected process exit that is safe to auto-reconnect and retry (never auth, quota,
/// invalid model, or user-cancelled errors).
pub(crate) fn is_transient_disconnect(err: &str) -> bool {
    if is_auth_text(err) || crate::accounts::is_quota_error(err) {
        return false;
    }
    let low = err.to_lowercase();
    const NON_RETRYABLE: &[&str] = &[
        "not offered",
        "unknown harness",
        "unknown coordinator",
        "not installed",
        "isn't installed",
        "cancelled by user",
        "canceled by user",
        "permission denied",
        "invalid model",
        "model not found",
    ];
    if NON_RETRYABLE.iter().any(|p| low.contains(p)) {
        return false;
    }
    const TRANSIENT: &[&str] = &[
        "stopped unexpectedly",
        "agent exited",
        "no activity from",
        "connection reset",
        "connection closed",
        "connection refused",
        "broken pipe",
        "unexpected eof",
        "stream closed",
        "transport closed",
        "channel closed",
        "econnreset",
        "etimedout",
        "enotfound",
        "eai_again",
        "epipe",
        "socket hang up",
        "network error",
        "dns",
        "server error",
        "internal server error",
        "bad gateway",
        "service unavailable",
        "gateway timeout",
        " 502",
        " 503",
        " 504",
        "overloaded",
        "response was interrupted",
        "timed out",
    ];
    TRANSIENT.iter().any(|p| low.contains(p))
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

    pub fn active_model(&self) -> Option<String> {
        match &self.driver {
            Driver::Acp(d) => d.active_model(),
            Driver::Codex(d) => d.active_model(),
            Driver::Claude(d) => d.active_model(),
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

    pub fn supports_steer(&self) -> bool {
        match &self.driver {
            Driver::Acp(d) => d.supports_steer(),
            Driver::Codex(d) => d.supports_steer(),
            Driver::Claude(d) => d.supports_steer(),
        }
    }

    pub async fn steer(&self, text: &str) -> Result<()> {
        match &self.driver {
            Driver::Acp(d) => d.steer(text).await,
            Driver::Codex(d) => d.steer(text).await,
            Driver::Claude(d) => d.steer(text).await,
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
    fn resolve_model_exact_case_and_transposed_tokens() {
        let avail = vec![
            "gemini-4-neon".to_string(),
            "gemini-4-hydrogen".to_string(),
            "claude-opus-5-5".to_string(),
        ];
        assert_eq!(resolve_model("gemini-4-neon", &avail).as_deref(), Some("gemini-4-neon"));
        assert_eq!(resolve_model("GEMINI-4-NEON", &avail).as_deref(), Some("gemini-4-neon"));
        assert_eq!(resolve_model("gemini-neon-4", &avail).as_deref(), Some("gemini-4-neon"));
        assert_eq!(resolve_model("claude-5-5-opus", &avail).as_deref(), Some("claude-opus-5-5"));
        assert_eq!(resolve_model("unknown-model", &avail), None);
        // Ambiguous token matches return None
        let amb = vec!["foo-1-2".to_string(), "foo-2-1".to_string()];
        assert_eq!(resolve_model("1-foo-2", &amb), None);
    }

    #[test]
    fn readonly_policy_allows_safe_inspection_and_blocks_mutations() {
        // Safe research commands (including the real commands from tvOS research)
        assert!(readonly_allows(Some("execute"), "gh issue view 6 -R RichardDorian/tvos --comments"));
        assert!(readonly_allows(Some("execute"), "gh pr diff 42"));
        assert!(readonly_allows(
            Some("execute"),
            "find docs/decisions src/lib/input policy src/bin/cecd src/bin/shell -maxdepth 4 -type f | sort"
        ));
        assert!(readonly_allows(Some("execute"), "git log --oneline -n 20 | head -n 5"));
        assert!(readonly_allows(Some("execute"), "git -C /tmp/repo status --short"));
        assert!(readonly_allows(Some("execute"), "git branch --show-current"));
        assert!(readonly_allows(Some("execute"), "rg -n \"KEY_OK\" src/ | wc -l"));
        assert!(readonly_allows(Some("execute"), "sed -n '1,80p' README.md"));
        assert!(readonly_allows(Some("execute"), "/run/current-system/sw/bin/zsh -lc 'git log -n 5'"));
        assert!(readonly_allows(Some("execute"), "Run mcp_swarm_list_threads"));
        assert!(readonly_allows(Some("read"), "Read README.md"));

        // Edits/deletes/moves always rejected
        assert!(!readonly_allows(Some("edit"), "Write z.txt"));
        assert!(!readonly_allows(Some("delete"), "Delete z.txt"));
        assert!(!readonly_allows(Some("move"), "Move a b"));

        // Mutating commands, redirections, chaining, and dangerous flags strictly rejected
        assert!(!readonly_allows(Some("execute"), "touch x.txt"));
        assert!(!readonly_allows(Some("execute"), "rm -rf ."));
        assert!(!readonly_allows(Some("execute"), "cat README.md > out.txt"));
        assert!(!readonly_allows(Some("execute"), "cat README.md >> out.txt"));
        assert!(!readonly_allows(Some("execute"), "git status && rm -rf ."));
        assert!(!readonly_allows(Some("execute"), "git status; touch pwned"));
        assert!(!readonly_allows(Some("execute"), "git status || touch pwned"));
        assert!(!readonly_allows(Some("execute"), "ls $(touch pwned)"));
        assert!(!readonly_allows(Some("execute"), "ls \"$(touch pwned)\""));
        assert!(!readonly_allows(Some("execute"), "ls `touch pwned`"));
        assert!(!readonly_allows(Some("execute"), "find . -delete"));
        assert!(!readonly_allows(Some("execute"), "find . -exec rm {} +"));
        assert!(!readonly_allows(Some("execute"), "sort -o out.txt README.md"));
        assert!(!readonly_allows(Some("execute"), "uniq in.txt out.txt"));
        assert!(!readonly_allows(Some("execute"), "sed -i 's/a/b/' README.md"));
        assert!(!readonly_allows(Some("execute"), "sed -n 'w pwned.txt' README.md"));
        assert!(!readonly_allows(Some("execute"), "git commit -m hi"));
        assert!(!readonly_allows(Some("execute"), "git checkout main"));
        assert!(!readonly_allows(Some("execute"), "git branch -D feat"));
        assert!(!readonly_allows(Some("execute"), "git -c core.pager='touch pwned' log"));
        assert!(!readonly_allows(Some("execute"), "gh issue close 6"));
        assert!(!readonly_allows(Some("execute"), "gh pr merge 6"));
        assert!(!readonly_allows(Some("execute"), "./evil.sh"));
        assert!(!readonly_allows(Some("execute"), "/bin/zsh -lc 'git log && rm -rf /'"));

        // Coordinator also allows strictly verified read-only inspection (e.g. agy running `ls -la`)
        // while keeping every mutating command, edit, and redirect strictly blocked.
        assert!(coordinator_allows(Some("execute"), "ls -la /home/ghadi/perso/video-edit"));
        assert!(coordinator_allows(Some("execute"), "gh issue view 6"));
        assert!(coordinator_allows(Some("execute"), "find . -type f | sort"));
        assert!(coordinator_allows(
            Some("execute"),
            "git -C /home/ghadi/perso/tvos remote -v && cd /home/ghadi/perso/tvos && gh issue list --limit 50 --json number,title,state,labels,assignees,updatedAt"
        ));
        assert!(readonly_allows(
            Some("execute"),
            "git status -s && ls -la && echo \"--- GIT LOG ---\" && git log --oneline -n 40"
        ));
        assert!(!coordinator_allows(Some("execute"), "ls -la && rm -rf /"));
        assert!(!coordinator_allows(Some("execute"), "cd /tmp && rm -rf ."));
        assert!(!coordinator_allows(Some("execute"), "git status & ls"));
        assert!(!coordinator_allows(Some("execute"), "git status &&"));
        assert!(!coordinator_allows(Some("execute"), "echo hi > out.txt"));
        assert!(!coordinator_allows(Some("execute"), "cat README.md > out.txt"));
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
            effort: None,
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

    #[test]
    fn transient_disconnect_classification() {
        assert!(is_transient_disconnect("Copilot stopped unexpectedly: connection reset by peer"));
        assert!(is_transient_disconnect("no activity from codex for 300s, turn ended"));
        assert!(is_transient_disconnect("HTTP 503 Service Unavailable"));
        assert!(is_transient_disconnect("DNS lookup failed: ENOTFOUND"));
        assert!(!is_transient_disconnect("authentication required: please login"));
        assert!(!is_transient_disconnect("You have hit your usage limit (429)"));
        assert!(!is_transient_disconnect("model `foo` not offered by claude"));
        assert!(!is_transient_disconnect("Info: Operation cancelled by user"));
    }
}
