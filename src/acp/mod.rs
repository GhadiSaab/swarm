//! ACP client: spawns one agent harness as a child process and drives it over the
//! Agent Client Protocol (JSON-RPC on stdio). Independent of the daemon so coordinators
//! and threads can reuse it.
//!
//! Model selection is per harness (see docs/spike-results.md):
//! - copilot: launch arg `--model <m>`
//! - codex:   launch args `-c model="<m>"`
//! - claude:  ACP `session/set_model` after session/new / session/load (falls back to
//!            `<cwd>/.claude/settings.json`, only when cwd is under swarm's data dir)
//! - agy, opencode and anything else: `session/set_config_option` with id `model`
#![allow(dead_code)]

use crate::config::{AcpSettings, HarnessDef};
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::*;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::{Agent, ByteStreams, JsonRpcRequest, UntypedMessage};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncBufReadExt;
use tokio::sync::{broadcast, oneshot, watch};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

pub type SessionId = String;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum AgentEvent {
    Text(String),
    Thought(String),
    ToolCall { title: String, status: String },
    FileEdit { path: PathBuf, added: u32, removed: u32 },
    /// Emitted for every permission request. With `auto_approve` it is already answered.
    Permission { id: String, title: String },
    /// Non-fatal error inside a turn (timeout, RPC error). Followed by `TurnEnded`.
    Error(String),
    TurnEnded { stop_reason: String },
    Exited { error: Option<String> },
}

/// One stdio MCP server offered to the agent in session/new and session/load.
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

/// How the harness names a call of swarm's MCP tool `tool`, if `title` is one:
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

/// Session modes that keep an agent from changing files, best first.
const READ_ONLY_MODES: &[&str] = &["read-only", "readonly", "read_only"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Claude,
    Codex,
    Copilot,
    Agy,
    OpenCode,
    Other,
}

fn kind_of(def: &HarnessDef) -> Kind {
    let by = |s: &str| match s {
        "claude" | "claude-code-acp" | "claude-agent-acp" => Some(Kind::Claude),
        "codex" | "codex-acp" => Some(Kind::Codex),
        "copilot" => Some(Kind::Copilot),
        "agy" => Some(Kind::Agy),
        "opencode" => Some(Kind::OpenCode),
        _ => None,
    };
    let bin = def
        .command
        .first()
        .and_then(|c| Path::new(c).file_name())
        .and_then(|f| f.to_str())
        .unwrap_or("");
    by(bin).or_else(|| by(&def.id)).unwrap_or(Kind::Other)
}

type PermReply = Box<dyn FnOnce(bool) + Send>;

struct Shared {
    events: broadcast::Sender<AgentEvent>,
    started: Instant,
    /// ms since `started` of the last message from the agent
    last_activity: AtomicU64,
    /// suppress events while session/load replays history
    replaying: AtomicBool,
    tool_titles: Mutex<HashMap<String, String>>,
    /// tool calls started and not finished yet: a long build is not the agent going quiet
    open_tools: Mutex<std::collections::HashSet<String>>,
    /// a prompt is in flight: updates outside a turn (late ones from a cancelled
    /// turn) are dropped
    in_turn: AtomicBool,
    /// `Exited` was emitted (exactly one per agent)
    exit_emitted: AtomicBool,
    permissions: Permissions,
    pending_perms: Mutex<HashMap<String, PermReply>>,
    perm_seq: AtomicU64,
    stderr_tail: Mutex<VecDeque<String>>,
    shutting_down: AtomicBool,
}

impl Shared {
    fn touch(&self) {
        self.last_activity.store(self.started.elapsed().as_millis() as u64, Ordering::Relaxed);
    }
    fn idle_for(&self) -> Duration {
        let last = Duration::from_millis(self.last_activity.load(Ordering::Relaxed));
        self.started.elapsed().saturating_sub(last)
    }
    fn emit(&self, ev: AgentEvent) {
        let _ = self.events.send(ev);
    }
    /// The one `Exited` event of this agent; later calls are ignored.
    fn emit_exited(&self, error: Option<String>) {
        if !self.exit_emitted.swap(true, Ordering::SeqCst) {
            self.emit(AgentEvent::Exited { error });
        }
    }
    fn stderr_text(&self) -> String {
        self.stderr_tail.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n")
    }

    fn on_update(&self, u: SessionUpdate) {
        self.touch();
        if self.replaying.load(Ordering::Relaxed) || !self.in_turn.load(Ordering::SeqCst) {
            return;
        }
        match u {
            SessionUpdate::AgentMessageChunk(c) => {
                if let ContentBlock::Text(t) = c.content {
                    self.emit(AgentEvent::Text(t.text));
                }
            }
            SessionUpdate::AgentThoughtChunk(c) => {
                if let ContentBlock::Text(t) = c.content {
                    self.emit(AgentEvent::Thought(t.text));
                }
            }
            SessionUpdate::ToolCall(tc) => {
                let id = tc.tool_call_id.0.to_string();
                self.track_tool(&id, &enum_str(&tc.status));
                self.tool_titles.lock().unwrap().insert(id, tc.title.clone());
                self.emit(AgentEvent::ToolCall { title: tc.title, status: enum_str(&tc.status) });
                self.emit_diffs(&tc.content);
            }
            SessionUpdate::ToolCallUpdate(u) => {
                let id = u.tool_call_id.0.to_string();
                let title = {
                    let mut titles = self.tool_titles.lock().unwrap();
                    if let Some(t) = &u.fields.title {
                        titles.insert(id.clone(), t.clone());
                    }
                    titles.get(&id).cloned().unwrap_or_default()
                };
                if let Some(st) = &u.fields.status {
                    self.track_tool(&id, &enum_str(st));
                    self.emit(AgentEvent::ToolCall { title, status: enum_str(st) });
                }
                if let Some(content) = &u.fields.content {
                    self.emit_diffs(content);
                }
            }
            _ => {}
        }
    }

    fn track_tool(&self, id: &str, status: &str) {
        let mut open = self.open_tools.lock().unwrap();
        match status {
            "completed" | "failed" => {
                open.remove(id);
            }
            _ => {
                open.insert(id.to_string());
            }
        }
    }

    fn emit_diffs(&self, content: &[ToolCallContent]) {
        for c in content {
            if let ToolCallContent::Diff(d) = c {
                let (added, removed) = line_delta(d.old_text.as_deref().unwrap_or(""), &d.new_text);
                self.emit(AgentEvent::FileEdit { path: d.path.clone(), added, removed });
            }
        }
    }
}

fn enum_str<T: serde::Serialize>(v: &T) -> String {
    match serde_json::to_value(v) {
        Ok(Value::String(s)) => s,
        Ok(other) => other.to_string(),
        Err(_) => String::new(),
    }
}

/// Lines added / removed between two texts after trimming the common prefix and suffix.
fn line_delta(old: &str, new: &str) -> (u32, u32) {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let pre = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..].iter().rev().zip(b[pre..].iter().rev()).take_while(|(x, y)| x == y).count();
    ((b.len() - pre - suf) as u32, (a.len() - pre - suf) as u32)
}

/// Agent error text: message plus data when present.
fn rpc_err_text(e: &agent_client_protocol::Error) -> String {
    let v = serde_json::to_value(e).unwrap_or(Value::Null);
    let msg = v["message"].as_str().map(str::to_owned).unwrap_or_else(|| format!("{e:?}"));
    match &v["data"] {
        Value::Null => msg,
        Value::String(s) if s.is_empty() || msg.contains(s.as_str()) => msg,
        Value::String(s) => format!("{msg}: {s}"),
        d => format!("{msg}: {d}"),
    }
}

/// ACP's `auth_required` code, or an unmistakable auth phrase matched on whole words
/// (a prompt error mentioning e.g. an "author" field must not kill a long-lived session).
fn is_auth_error(e: &agent_client_protocol::Error) -> bool {
    let v = serde_json::to_value(e).unwrap_or(Value::Null);
    v["code"].as_i64() == Some(-32000) || is_auth_text(&rpc_err_text(e))
}

fn is_auth_text(t: &str) -> bool {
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

/// Resolve a command name on PATH and follow symlinks.
fn resolve_real(cmd: &str) -> Option<PathBuf> {
    let p = if cmd.contains('/') {
        PathBuf::from(cmd)
    } else {
        std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(cmd)).find(|p| p.is_file())?
    };
    std::fs::canonicalize(p).ok()
}

pub struct AgentHandle {
    def: HarnessDef,
    kind: Kind,
    cwd: PathBuf,
    mcp: Vec<McpServerSpec>,
    opts: AgentOptions,
    conn: ConnectionTo<Agent>,
    shared: Arc<Shared>,
    exited: watch::Receiver<bool>,
    pid: i32,
    stop: Mutex<Option<oneshot::Sender<()>>>,
    session: Mutex<Option<SessionId>>,
    load_supported: bool,
    /// Model IDs advertised by the agent in `session/new` / `session/load`.
    discovered_models: Mutex<Vec<String>>,
    /// The unanswered prompt of a turn that ended on the idle timeout. The next turn
    /// waits for it so the cancelled turn's late updates can't land in the new one.
    stale_turn: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// Clears `in_turn` however `prompt` returns.
struct TurnGuard<'a>(&'a Shared);
impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        self.0.in_turn.store(false, Ordering::SeqCst);
    }
}

impl AgentHandle {
    /// Spawn the harness with default options (auto-approve, default timeouts) and initialize it.
    pub async fn spawn(def: &HarnessDef, cwd: &Path, mcp: Vec<McpServerSpec>) -> Result<AgentHandle> {
        Self::spawn_with(def, cwd, mcp, AgentOptions::default()).await
    }

    pub async fn spawn_with(def: &HarnessDef, cwd: &Path, mcp: Vec<McpServerSpec>, opts: AgentOptions) -> Result<AgentHandle> {
        let kind = kind_of(def);
        let (prog, base_args) = def.command.split_first().ok_or_else(|| anyhow!("harness {} has an empty command", def.id))?;
        let mut args: Vec<String> = base_args.to_vec();
        if let Some(m) = &def.model {
            match kind {
                Kind::Copilot => args.extend(["--model".into(), m.clone()]),
                Kind::Codex => args.extend(["-c".into(), format!("model=\"{m}\"")]),
                _ => {}
            }
        }
        let mut cmd = tokio::process::Command::new(prog);
        cmd.args(&args)
            .current_dir(cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        if kind == Kind::Claude {
            // use the user's subscription login, never an API key from the environment
            cmd.env_remove("ANTHROPIC_API_KEY");
            if !def.env.contains_key("CLAUDE_CODE_EXECUTABLE") {
                if let Some(real) = resolve_real("claude") {
                    cmd.env("CLAUDE_CODE_EXECUTABLE", real);
                }
            }
        }
        cmd.envs(&def.env);
        let mut child = cmd.spawn().with_context(|| format!("spawning {} ({})", def.id, def.command.join(" ")))?;
        let pid = child.id().ok_or_else(|| anyhow!("agent exited immediately"))? as i32;
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();

        let (events, _) = broadcast::channel(1024);
        let shared = Arc::new(Shared {
            events,
            started: Instant::now(),
            last_activity: AtomicU64::new(0),
            replaying: AtomicBool::new(false),
            tool_titles: Mutex::new(HashMap::new()),
            open_tools: Mutex::new(std::collections::HashSet::new()),
            in_turn: AtomicBool::new(false),
            exit_emitted: AtomicBool::new(false),
            permissions: opts.permissions,
            pending_perms: Mutex::new(HashMap::new()),
            perm_seq: AtomicU64::new(0),
            stderr_tail: Mutex::new(VecDeque::new()),
            shutting_down: AtomicBool::new(false),
        });

        // stderr tail, for error messages when the agent dies
        let sh = shared.clone();
        let stderr_done = tokio::spawn(async move {
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                let mut t = sh.stderr_tail.lock().unwrap();
                t.push_back(l);
                if t.len() > 20 {
                    t.pop_front();
                }
            }
        });

        // child exit watcher
        let (exit_tx, exited) = watch::channel(false);
        let sh = shared.clone();
        tokio::spawn(async move {
            let status = child.wait().await;
            let _ = tokio::time::timeout(Duration::from_millis(500), stderr_done).await;
            let error = if sh.shutting_down.load(Ordering::Relaxed) {
                None
            } else {
                match status {
                    Ok(s) if s.success() => None,
                    Ok(s) => Some(format!("agent exited ({s}){}", tail_suffix(&sh.stderr_text()))),
                    Err(e) => Some(format!("waiting for agent: {e}")),
                }
            };
            let _ = exit_tx.send(true);
            sh.emit_exited(error);
        });

        // ACP connection, kept alive until `stop` fires
        let (conn_tx, conn_rx) = oneshot::channel::<ConnectionTo<Agent>>();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let sh_n = shared.clone();
        let sh_p = shared.clone();
        let transport = ByteStreams::new(stdin.compat_write(), stdout.compat());
        tokio::spawn(async move {
            let r = agent_client_protocol::Client
                .v1()
                .on_receive_notification(
                    async move |n: SessionNotification, _cx| {
                        sh_n.on_update(n.update);
                        Ok(())
                    },
                    agent_client_protocol::on_receive_notification!(),
                )
                .on_receive_request(
                    async move |req: RequestPermissionRequest, responder, _c| {
                        sh_p.touch();
                        let title = req.tool_call.fields.title.clone().unwrap_or_else(|| "permission".into());
                        let kind = req.tool_call.fields.kind.as_ref().map(enum_str);
                        let id = format!("perm-{}", sh_p.perm_seq.fetch_add(1, Ordering::Relaxed) + 1);
                        let options = req.options.clone();
                        let reply = move |allow: bool| {
                            let kinds: &[PermissionOptionKind] = if allow {
                                &[PermissionOptionKind::AllowOnce, PermissionOptionKind::AllowAlways]
                            } else {
                                &[PermissionOptionKind::RejectOnce, PermissionOptionKind::RejectAlways]
                            };
                            let pick = kinds
                                .iter()
                                .find_map(|k| options.iter().find(|o| o.kind == *k).map(|o| o.option_id.clone()));
                            let outcome = match pick {
                                Some(o) => RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(o)),
                                None => RequestPermissionOutcome::Cancelled,
                            };
                            let _ = responder.respond(RequestPermissionResponse::new(outcome));
                        };
                        match sh_p.permissions {
                            Permissions::Allow => reply(true),
                            Permissions::Deny => reply(false),
                            Permissions::Coordinator => {
                                let ok = coordinator_allows(kind.as_deref(), &title);
                                eprintln!(
                                    "swarm: coordinator permission {} (kind {}) → {}",
                                    title,
                                    kind.as_deref().unwrap_or("none"),
                                    if ok { "allow" } else { "reject" }
                                );
                                reply(ok)
                            }
                            Permissions::Ask => {
                                // only a request someone has to answer becomes an event
                                sh_p.pending_perms.lock().unwrap().insert(id.clone(), Box::new(reply));
                                sh_p.emit(AgentEvent::Permission { id, title: title.clone() });
                            }
                        }
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_with(transport, async move |conn: ConnectionTo<Agent>| {
                    let _ = conn_tx.send(conn);
                    let _ = stop_rx.await;
                    Ok(())
                })
                .await;
            if let Err(e) = r {
                eprintln!("swarm: acp connection ended: {e:?}");
            }
        });
        let conn = conn_rx.await.map_err(|_| anyhow!("ACP connection to {} failed to start", def.id))?;

        let mut h = AgentHandle {
            def: def.clone(),
            kind,
            cwd: cwd.to_path_buf(),
            mcp,
            opts,
            conn,
            shared,
            exited,
            pid,
            stop: Mutex::new(Some(stop_tx)),
            session: Mutex::new(None),
            load_supported: false,
            discovered_models: Mutex::new(Vec::new()),
            stale_turn: Mutex::new(None),
        };
        let init = h
            .call_typed(InitializeRequest::new(ProtocolVersion::V1), Some(h.opts.startup_timeout), "initialize")
            .await
            .map_err(|e| h.fatal(e))?;
        h.load_supported = init.agent_capabilities.load_session;
        Ok(h)
    }

    pub fn events(&self) -> broadcast::Receiver<AgentEvent> {
        self.shared.events.subscribe()
    }

    pub fn supports_load(&self) -> bool {
        self.load_supported
    }

    pub fn session_id(&self) -> Option<SessionId> {
        self.session.lock().unwrap().clone()
    }

    pub fn harness(&self) -> &HarnessDef {
        &self.def
    }

    /// Model IDs advertised by this agent during `session/new` / `session/load`.
    pub fn discovered_models(&self) -> Vec<String> {
        self.discovered_models.lock().unwrap().clone()
    }

    fn record_models(&self, resp: &Value) {
        let found = extract_models(resp);
        if !found.is_empty() {
            *self.discovered_models.lock().unwrap() = found;
        }
    }

    /// The agent process is gone (crashed, killed, or shut down).
    /// The agent's process id (its process group leader).
    pub fn pid(&self) -> i32 {
        self.pid
    }

    pub fn has_exited(&self) -> bool {
        *self.exited.borrow() || self.shared.shutting_down.load(Ordering::Relaxed)
    }

    fn mcp_json(&self) -> Vec<Value> {
        self.mcp
            .iter()
            .filter_map(|m| {
                let (cmd, args) = m.command.split_first()?;
                let env = m.env.iter().map(|(k, v)| EnvVariable::new(k.clone(), v.clone())).collect();
                let s = McpServer::Stdio(McpServerStdio::new(m.name.clone(), PathBuf::from(cmd)).args(args.to_vec()).env(env));
                serde_json::to_value(s).ok()
            })
            .collect()
    }

    pub async fn new_session(&self) -> Result<SessionId> {
        let resp = self.session_new().await?;
        self.record_models(&resp);
        let mut sid = resp["sessionId"].as_str().ok_or_else(|| anyhow!("session/new returned no sessionId"))?.to_string();
        if let Some(m) = self.def.model.clone() {
            match self.apply_model(&sid, &m, &resp).await {
                Ok(()) => {}
                Err(e) if self.kind == Kind::Claude && resp.get("models").map_or(true, Value::is_null) => {
                    // adapter has no ACP model selection: per-cwd settings, only in dirs swarm owns
                    if !self.cwd_is_owned() {
                        return Err(self.fatal(anyhow!("{e}; cannot set the model for {} outside swarm's data dir", self.def.id)));
                    }
                    eprintln!("swarm: {} model -> `{m}` via <cwd>/.claude/settings.json ({e:#})", self.def.id);
                    let dir = self.cwd.join(".claude");
                    std::fs::create_dir_all(&dir)?;
                    std::fs::write(dir.join("settings.json"), json!({ "model": m }).to_string())?;
                    let resp = self.session_new().await?;
                    sid = resp["sessionId"].as_str().ok_or_else(|| anyhow!("session/new returned no sessionId"))?.to_string();
                }
                Err(e) => return Err(self.fatal(e)),
            }
        }
        self.apply_read_only(&sid, &resp).await?;
        *self.session.lock().unwrap() = Some(sid.clone());
        Ok(sid)
    }

    /// For read-only sessions: `session/set_mode` to the agent's read-only mode if it has one.
    async fn apply_read_only(&self, sid: &str, resp: &Value) -> Result<()> {
        if !self.opts.read_only {
            return Ok(());
        }
        let ids: Vec<&str> = resp["modes"]["availableModes"]
            .as_array()
            .map(|a| a.iter().filter_map(|m| m["id"].as_str()).collect())
            .unwrap_or_default();
        let Some(mode) = READ_ONLY_MODES.iter().find(|m| ids.contains(m)) else {
            // no such mode: the permission rules are what keeps it from changing files
            return Ok(());
        };
        if resp["modes"]["currentModeId"].as_str() == Some(mode) {
            return Ok(());
        }
        eprintln!("swarm: {} session -> mode `{mode}`", self.def.id);
        let req = UntypedMessage::new("session/set_mode", json!({ "sessionId": sid, "modeId": mode })).map_err(|e| anyhow!("{e:?}"))?;
        self.call_typed(req, Some(self.opts.startup_timeout), "session/set_mode").await.map_err(|e| self.fatal(e))?;
        Ok(())
    }

    async fn session_new(&self) -> Result<Value> {
        let req = UntypedMessage::new("session/new", json!({ "cwd": self.cwd, "mcpServers": self.mcp_json() }))
            .map_err(|e| anyhow!("{e:?}"))?;
        self.call_typed(req, Some(self.opts.startup_timeout), "session/new").await.map_err(|e| self.fatal(e))
    }

    pub async fn load_session(&self, id: SessionId) -> Result<()> {
        if !self.load_supported {
            bail!("{} does not support session/load", self.def.id);
        }
        let req = UntypedMessage::new(
            "session/load",
            json!({ "sessionId": id, "cwd": self.cwd, "mcpServers": self.mcp_json() }),
        )
        .map_err(|e| anyhow!("{e:?}"))?;
        self.shared.replaying.store(true, Ordering::Relaxed);
        let r = self.call_typed(req, Some(self.opts.startup_timeout), "session/load").await;
        // replayed history arrives before the response; let in-flight notifications drain
        tokio::time::sleep(Duration::from_millis(100)).await;
        self.shared.replaying.store(false, Ordering::Relaxed);
        let resp = r?;
        self.record_models(&resp);
        if let Some(m) = self.def.model.clone() {
            if let Err(e) = self.apply_model(&id, &m, &resp).await {
                if !(self.kind == Kind::Claude && self.cwd.join(".claude/settings.json").is_file()) {
                    return Err(e);
                }
            }
        }
        self.apply_read_only(&id.to_string(), &resp).await?;
        *self.session.lock().unwrap() = Some(id);
        Ok(())
    }

    fn cwd_is_owned(&self) -> bool {
        let data = std::fs::canonicalize(crate::paths::data_dir()).unwrap_or_else(|_| crate::paths::data_dir());
        let cwd = std::fs::canonicalize(&self.cwd).unwrap_or_else(|_| self.cwd.clone());
        cwd.starts_with(data)
    }

    async fn apply_model(&self, sid: &str, model: &str, resp: &Value) -> Result<()> {
        match self.kind {
            Kind::Copilot | Kind::Codex => Ok(()), // launch args
            Kind::Claude => {
                let avail = resp["models"]["availableModels"]
                    .as_array()
                    .ok_or_else(|| anyhow!("{} does not offer ACP model selection", self.def.id))?;
                let ml = model.to_lowercase();
                let pick = avail
                    .iter()
                    .find(|m| m["modelId"].as_str() == Some(model))
                    .or_else(|| {
                        avail.iter().find(|m| {
                            let id = m["modelId"].as_str().unwrap_or("").to_lowercase();
                            let name = m["name"].as_str().unwrap_or("").to_lowercase();
                            id.contains(&ml) || name.contains(&ml)
                        })
                    })
                    .and_then(|m| m["modelId"].as_str())
                    .ok_or_else(|| {
                        let ids: Vec<&str> = avail.iter().filter_map(|m| m["modelId"].as_str()).collect();
                        anyhow!("model `{model}` not offered by {} (available: {})", self.def.id, ids.join(", "))
                    })?;
                if resp["models"]["currentModelId"].as_str() == Some(pick) {
                    eprintln!("swarm: {} model `{pick}` already current", self.def.id);
                    return Ok(());
                }
                eprintln!("swarm: {} model -> `{pick}` via session/set_model", self.def.id);
                let req = UntypedMessage::new("session/set_model", json!({ "sessionId": sid, "modelId": pick }))
                    .map_err(|e| anyhow!("{e:?}"))?;
                self.call_typed(req, Some(self.opts.startup_timeout), "session/set_model").await?;
                Ok(())
            }
            Kind::Agy | Kind::OpenCode | Kind::Other => {
                let current = resp["configOptions"]
                    .as_array()
                    .and_then(|o| o.iter().find(|o| o["id"] == "model"))
                    .and_then(|o| o["currentValue"].as_str());
                if current == Some(model) {
                    eprintln!("swarm: {} model `{model}` already current", self.def.id);
                    return Ok(());
                }
                eprintln!("swarm: {} model -> `{model}` via session/set_config_option", self.def.id);
                let req = UntypedMessage::new(
                    "session/set_config_option",
                    json!({ "sessionId": sid, "configId": "model", "value": model }),
                )
                .map_err(|e| anyhow!("{e:?}"))?;
                self.call_typed(req, Some(self.opts.startup_timeout), "session/set_config_option")
                    .await
                    .with_context(|| format!("setting model `{model}` on {}", self.def.id))?;
                Ok(())
            }
        }
    }

    /// Run one turn: send the prompt and wait until the agent ends the turn.
    /// Events stream through `events()`; always ends with `TurnEnded` or `Exited`.
    pub async fn prompt(&self, text: String) -> Result<()> {
        let sid = self.session_id().ok_or_else(|| anyhow!("no session: call new_session or load_session first"))?;
        let req = PromptRequest::new(SessionId::from(sid.clone()), vec![ContentBlock::Text(TextContent::new(text))]);
        // a tool call a previous turn never closed must not keep this one from timing out
        self.shared.open_tools.lock().unwrap().clear();
        let stale = self.stale_turn.lock().unwrap().take();
        if let Some(stale) = stale {
            // a cancelled turn is still finishing: its updates are dropped (not in a turn)
            let _ = tokio::time::timeout(self.opts.startup_timeout, stale).await;
        }
        self.shared.in_turn.store(true, Ordering::SeqCst);
        let _guard = TurnGuard(&self.shared);
        self.shared.touch();
        let mut fut = Box::pin(self.conn.send_request(req).block_task());
        let mut exited = self.exited.clone();
        let idle = self.opts.turn_idle_timeout;
        loop {
            let wait = idle.saturating_sub(self.shared.idle_for());
            tokio::select! {
                r = &mut fut => {
                    return match r {
                        Ok(resp) => {
                            self.shared.emit(AgentEvent::TurnEnded { stop_reason: enum_str(&resp.stop_reason) });
                            Ok(())
                        }
                        Err(e) if is_auth_error(&e) => Err(self.fatal(anyhow!("{}", rpc_err_text(&e)))),
                        Err(e) => {
                            let msg = rpc_err_text(&e);
                            self.shared.emit(AgentEvent::Error(msg.clone()));
                            self.shared.emit(AgentEvent::TurnEnded { stop_reason: "error".into() });
                            Err(anyhow!(msg))
                        }
                    };
                }
                _ = wait_exit(&mut exited) => {
                    bail!("agent exited during the turn{}", tail_suffix(&self.shared.stderr_text()));
                }
                _ = tokio::time::sleep(wait) => {
                    if !self.shared.pending_perms.lock().unwrap().is_empty() || !self.shared.open_tools.lock().unwrap().is_empty() {
                        // waiting for the user's answer, or for a long tool call (a build, a
                        // test run), is not the agent going quiet
                        self.shared.touch();
                        continue;
                    }
                    if self.shared.idle_for() >= idle {
                        self.shared.in_turn.store(false, Ordering::SeqCst);
                        self.cancel();
                        let limit = self.opts.startup_timeout;
                        *self.stale_turn.lock().unwrap() = Some(tokio::spawn(async move {
                            let _ = tokio::time::timeout(limit, fut).await;
                        }));
                        let msg = format!("no activity from {} for {}s, turn ended", self.def.id, idle.as_secs());
                        self.shared.emit(AgentEvent::Error(msg.clone()));
                        self.shared.emit(AgentEvent::TurnEnded { stop_reason: "error".into() });
                        bail!(msg);
                    }
                }
            }
        }
    }

    /// Ask the agent to stop the current turn (session/cancel).
    pub fn cancel(&self) {
        if let Some(sid) = self.session_id() {
            let _ = self.conn.send_notification(CancelNotification::new(SessionId::from(sid)));
        }
    }

    /// Answer a pending permission request (only used without `auto_approve`).
    pub fn respond_permission(&self, id: &str, allow: bool) -> Result<()> {
        let f = self.shared.pending_perms.lock().unwrap().remove(id).ok_or_else(|| anyhow!("no pending permission {id}"))?;
        f(allow);
        Ok(())
    }

    /// Stop the agent: close the connection, SIGTERM its process group, SIGKILL after 2 s.
    pub async fn shutdown(&self) {
        self.shared.shutting_down.store(true, Ordering::Relaxed);
        if let Some(s) = self.stop.lock().unwrap().take() {
            let _ = s.send(());
        }
        unsafe { libc::killpg(self.pid, libc::SIGTERM) };
        let mut ex = self.exited.clone();
        if tokio::time::timeout(Duration::from_secs(2), wait_exit(&mut ex)).await.is_err() {
            unsafe { libc::killpg(self.pid, libc::SIGKILL) };
        }
    }

    /// Request with an optional overall timeout, failing fast if the agent exits.
    async fn call_typed<R: JsonRpcRequest>(&self, req: R, timeout: Option<Duration>, what: &str) -> Result<R::Response> {
        let fut = self.conn.send_request(req).block_task();
        let mut exited = self.exited.clone();
        let limit = timeout.unwrap_or(Duration::MAX);
        tokio::select! {
            r = tokio::time::timeout(limit, fut) => match r {
                Ok(Ok(v)) => Ok(v),
                Ok(Err(e)) => Err(anyhow!("{}", rpc_err_text(&e))),
                Err(_) => Err(anyhow!("{what} timed out after {}s", limit.as_secs())),
            },
            _ = wait_exit(&mut exited) => {
                Err(anyhow!("agent exited during {what}{}", tail_suffix(&self.shared.stderr_text())))
            }
        }
    }

    /// A startup / auth failure: report it as `Exited { error }` and stop the agent.
    fn fatal(&self, e: anyhow::Error) -> anyhow::Error {
        let msg = format!("{e:#}");
        if !self.shared.shutting_down.swap(true, Ordering::Relaxed) {
            self.shared.emit_exited(Some(msg.clone()));
            if let Some(s) = self.stop.lock().unwrap().take() {
                let _ = s.send(());
            }
            unsafe { libc::killpg(self.pid, libc::SIGTERM) };
        }
        anyhow!(msg)
    }
}

impl Drop for AgentHandle {
    fn drop(&mut self) {
        if *self.exited.borrow() {
            return;
        }
        self.shared.shutting_down.store(true, Ordering::Relaxed);
        let pid = self.pid;
        unsafe { libc::killpg(pid, libc::SIGTERM) };
        let ex = self.exited.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            if !*ex.borrow() {
                unsafe { libc::killpg(pid, libc::SIGKILL) };
            }
        });
    }
}

async fn wait_exit(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|v| *v).await;
}

fn tail_suffix(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() {
        String::new()
    } else {
        format!(": {s}")
    }
}

/// Model IDs advertised in an ACP `session/new` or `session/load` response:
/// `models.availableModels[*].modelId` (Claude-style) or `configOptions[id="model"].options[*].value`.
fn extract_models(resp: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |s: &str| {
        let s = s.trim();
        if !s.is_empty() && !out.iter().any(|x| x == s) {
            out.push(s.to_string());
        }
    };
    if let Some(arr) = resp["models"]["availableModels"].as_array() {
        for m in arr {
            if let Some(id) = m["modelId"].as_str() {
                push(id);
            }
        }
    }
    if let Some(opts) = resp["configOptions"].as_array() {
        for o in opts {
            if o["id"].as_str() == Some("model") {
                if let Some(vals) = o["options"].as_array() {
                    for v in vals {
                        if let Some(id) = v["value"].as_str().or_else(|| v["id"].as_str()) {
                            push(id);
                        }
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(mode: &str) -> HarnessDef {
        HarnessDef {
            id: format!("fake-{mode}"),
            name: "Fake".into(),
            command: vec![concat!(env!("CARGO_MANIFEST_DIR"), "/tests/e2e/fake-acp-agent.py").into()],
            model: None,
            models: Vec::new(),
            color: "#000000".into(),
            coordinator: false,
            env: [("FAKE_MODE".to_string(), mode.to_string())].into_iter().collect(),
        }
    }

    #[test]
    fn auth_text_whole_words() {
        assert!(is_auth_text("Authentication required: run `x login` first"));
        assert!(is_auth_text("You are not logged in."));
        assert!(is_auth_text("401 Unauthorized"));
        assert!(!is_auth_text("Internal error: unknown author field"));
        assert!(!is_auth_text("could not read src/auth/login.ts"));
        assert!(!is_auth_text("credentials.json not found"));
    }

    /// A fatal startup error emits exactly one `Exited` (not `Some` then `None`).
    #[tokio::test(flavor = "multi_thread")]
    async fn one_exited_after_fatal() {
        let dir = std::env::temp_dir();
        let h = AgentHandle::spawn(&fake("auth"), &dir, vec![]).await.unwrap();
        let mut rx = h.events();
        assert!(h.new_session().await.is_err());
        let mut exits = 0;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while let Ok(Ok(ev)) = tokio::time::timeout_at(deadline, rx.recv()).await {
            if matches!(ev, AgentEvent::Exited { .. }) {
                exits += 1;
            }
        }
        assert_eq!(exits, 1);
        assert!(h.has_exited());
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
}
