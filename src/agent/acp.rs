//! ACP driver: spawns one agent harness as a child process and drives it over the
//! Agent Client Protocol (JSON-RPC on stdio).
//!
//! Model selection is per harness (see docs/spike-results.md):
//! - copilot: launch arg `--model <m>`
//! - codex: launch args `-c model="<m>"`
//! - claude: ACP `session/set_model` after session/new / session/load (falls back to
//!   `<cwd>/.claude/settings.json`, only when cwd is under swarm's data dir)
//! - agy, opencode and anything else: `session/set_config_option` with id `model`

use super::{
    build_spawn_command, decide, drop_process_group, idle_since, is_auth_text, line_delta, prepare_mcp, tail_suffix,
    touch_activity, wait_exit, AgentEvent, AgentOptions, McpServerSpec, OwnerCheck, PermReply, PermRequest,
    Permissions, SessionId,
};
use crate::config::HarnessDef;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::*;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::{Agent, ByteStreams, JsonRpcRequest, UntypedMessage};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncBufReadExt;
use tokio::sync::{broadcast, oneshot, watch};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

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
    let bin = def.command.first().and_then(|c| Path::new(c).file_name()).and_then(|f| f.to_str()).unwrap_or("");
    by(bin).or_else(|| by(&def.id)).unwrap_or(Kind::Other)
}

struct Shared {
    events: broadcast::Sender<AgentEvent>,
    started: Instant,
    last_activity: AtomicU64,
    replaying: AtomicBool,
    tool_titles: Mutex<HashMap<String, String>>,
    open_tools: Mutex<std::collections::HashSet<String>>,
    in_turn: AtomicBool,
    exit_emitted: AtomicBool,
    permissions: Permissions,
    owner: Option<OwnerCheck>,
    pending_perms: Mutex<HashMap<String, PermReply>>,
    perm_seq: AtomicU64,
    stderr_tail: Mutex<VecDeque<String>>,
    shutting_down: AtomicBool,
    /// Latest `SessionUpdate::UsageUpdate` `(used_tokens, cost_usd)` observed during the current turn.
    last_usage_update: Mutex<Option<(u64, f64)>>,
}

impl Shared {
    fn touch(&self) {
        touch_activity(self.started, &self.last_activity);
    }
    fn idle_for(&self) -> Duration {
        idle_since(self.started, &self.last_activity)
    }
    fn emit(&self, ev: AgentEvent) {
        let _ = self.events.send(ev);
    }
    fn emit_exited(&self, error: Option<String>) {
        if !self.exit_emitted.swap(true, Ordering::SeqCst) {
            self.emit(AgentEvent::Exited { error });
        }
    }
    fn stderr_text(&self) -> String {
        self.stderr_tail.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect::<Vec<_>>().join("\n")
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
                self.tool_titles.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tc.title.clone());
                self.emit(AgentEvent::ToolCall { title: tc.title, status: enum_str(&tc.status) });
                self.emit_diffs(&tc.content);
            }
            SessionUpdate::ToolCallUpdate(u) => {
                let id = u.tool_call_id.0.to_string();
                let title = {
                    let mut titles = self.tool_titles.lock().unwrap_or_else(|e| e.into_inner());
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
            SessionUpdate::UsageUpdate(u) => {
                let cost = u.cost.as_ref().map(|c| c.amount).unwrap_or(0.0);
                if u.used > 0 {
                    self.emit(AgentEvent::Context { used: u.used, window: (u.size > 0).then_some(u.size) });
                }
                if u.used > 0 || cost > 0.0 {
                    *self.last_usage_update.lock().unwrap_or_else(|e| e.into_inner()) = Some((u.used, cost));
                }
            }
            _ => {}
        }
    }

    fn track_tool(&self, id: &str, status: &str) {
        let mut open = self.open_tools.lock().unwrap_or_else(|e| e.into_inner());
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

fn is_auth_error(e: &agent_client_protocol::Error) -> bool {
    let v = serde_json::to_value(e).unwrap_or(Value::Null);
    v["code"].as_i64() == Some(-32000) || is_auth_text(&rpc_err_text(e))
}

fn resolve_real(cmd: &str) -> Option<PathBuf> {
    let p = if cmd.contains('/') {
        PathBuf::from(cmd)
    } else {
        std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(cmd)).find(|p| p.is_file())?
    };
    std::fs::canonicalize(p).ok()
}

pub struct AcpDriver {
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
    discovered_models: Mutex<Vec<String>>,
    active_model: Mutex<Option<String>>,
    stale_turn: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

struct TurnGuard<'a>(&'a Shared);
impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        self.0.in_turn.store(false, Ordering::SeqCst);
    }
}

impl AcpDriver {
    pub async fn spawn_with(
        def: &HarnessDef,
        cwd: &Path,
        mcp: Vec<McpServerSpec>,
        opts: AgentOptions,
    ) -> Result<AcpDriver> {
        let kind = kind_of(def);
        let (prog, base_args) =
            def.command.split_first().ok_or_else(|| anyhow!("harness {} has an empty command", def.id))?;
        let mut args: Vec<String> = base_args.to_vec();
        if let Some(m) = &def.model {
            match kind {
                Kind::Copilot => args.extend(["--model".into(), m.clone()]),
                Kind::Codex => args.extend(["-c".into(), format!("model=\"{m}\"")]),
                _ => {}
            }
        }
        if let Some(e) = def.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            match kind {
                Kind::Copilot if !args.iter().any(|a| a == "--reasoning-effort") => {
                    args.extend(["--reasoning-effort".into(), e.to_string()]);
                }
                // agy: `agy acp` rejects `--effort` (interactive-only flag) and exits with usage;
                // effort is applied after session/new via the `thought_level` config option.
                Kind::Codex if !args.iter().any(|a| a.contains("model_reasoning_effort")) => {
                    args.extend(["-c".into(), format!("model_reasoning_effort=\"{e}\"")]);
                }
                _ => {}
            }
        }
        // Coordinator lean mode: strip unused built-in MCPs/customizations without lowering
        // reasoning effort or forcing context compaction.
        if opts.permissions == Permissions::Coordinator {
            match kind {
                Kind::Copilot => {
                    for flag in ["--disable-builtin-mcps", "--no-custom-instructions"] {
                        if !args.iter().any(|a| a == flag) {
                            args.push(flag.into());
                        }
                    }
                }
                Kind::Agy => {
                    if !args.iter().any(|a| a.starts_with("--include-default-customizations")) {
                        args.push("--include-default-customizations=false".into());
                    }
                }
                _ => {}
            }
        }

        // Normal worker threads in `auto` mode run in their own git worktree: lift per-harness
        // path/tool/sandbox restrictions so builds, sockets, Nix, git push, and gh all work.
        if !opts.read_only && opts.permissions == Permissions::Allow {
            match kind {
                Kind::Copilot if !args.iter().any(|a| a == "--allow-all") => {
                    args.push("--allow-all".into());
                }
                Kind::Agy if !args.iter().any(|a| a == "--dangerously-skip-permissions") => {
                    args.push("--dangerously-skip-permissions".into());
                }
                Kind::Codex => {
                    args.extend(["-c".into(), "sandbox_mode=\"danger-full-access\"".into()]);
                }
                _ => {}
            }
        }
        if !def.is_remote() {
            args = drop_unsupported_flags(&def.id, prog, base_args, args, &def.env).await;
        }
        let (mcp, remote_mcp_sock) = prepare_mcp(def, mcp);
        let mut extra_env = std::collections::BTreeMap::new();
        let mut remove_env: Vec<&str> = Vec::new();
        if kind == Kind::Claude {
            remove_env.push("ANTHROPIC_API_KEY");
            if !def.is_remote() && !def.env.contains_key("CLAUDE_CODE_EXECUTABLE") {
                if let Some(real) = resolve_real("claude") {
                    extra_env.insert("CLAUDE_CODE_EXECUTABLE".into(), real.to_string_lossy().into_owned());
                }
            }
        }
        let mut cmd = build_spawn_command(def, cwd, prog, &args, &extra_env, &remove_env, remote_mcp_sock.as_deref());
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
            owner: opts.owner.clone(),
            pending_perms: Mutex::new(HashMap::new()),
            perm_seq: AtomicU64::new(0),
            stderr_tail: Mutex::new(VecDeque::new()),
            shutting_down: AtomicBool::new(false),
            last_usage_update: Mutex::new(None),
        });

        let sh = shared.clone();
        let stderr_done = tokio::spawn(async move {
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                let mut t = sh.stderr_tail.lock().unwrap_or_else(|e| e.into_inner());
                t.push_back(l);
                if t.len() > 20 {
                    t.pop_front();
                }
            }
        });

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
                        let mut paths: Vec<PathBuf> = req
                            .tool_call
                            .fields
                            .locations
                            .as_ref()
                            .map(|ls| ls.iter().map(|l| l.path.clone()).collect())
                            .unwrap_or_default();
                        if let Some(content) = &req.tool_call.fields.content {
                            for c in content {
                                if let ToolCallContent::Diff(d) = c {
                                    if !paths.contains(&d.path) {
                                        paths.push(d.path.clone());
                                    }
                                }
                            }
                        }
                        let command = req.tool_call.fields.raw_input.as_ref().and_then(|v| {
                            v.get("command").and_then(|c| match c {
                                Value::String(s) => Some(s.clone()),
                                Value::Array(a) => {
                                    Some(a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
                                }
                                _ => None,
                            })
                        });
                        let preq = PermRequest { kind: kind.clone(), title: title.clone(), command, paths };
                        match decide(sh_p.permissions, &preq, sh_p.owner.as_ref()) {
                            None => {
                                sh_p.pending_perms
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .insert(id.clone(), Box::new(reply));
                                sh_p.emit(AgentEvent::Permission { id, title: title.clone() });
                            }
                            Some(d) => {
                                if !matches!(sh_p.permissions, Permissions::Allow) {
                                    eprintln!(
                                        "swarm: {:?} permission {} (kind {}) → {}",
                                        sh_p.permissions,
                                        title,
                                        kind.as_deref().unwrap_or("none"),
                                        if d.allow { "allow" } else { "reject" }
                                    );
                                }
                                if !d.allow {
                                    sh_p.emit(AgentEvent::PolicyDenied { title: title.clone(), reason: d.reason });
                                }
                                reply(d.allow)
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

        let mut h = AcpDriver {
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
            active_model: Mutex::new(def.model.clone()),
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
        self.session.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn harness(&self) -> &HarnessDef {
        &self.def
    }

    pub fn discovered_models(&self) -> Vec<String> {
        self.discovered_models.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn active_model(&self) -> Option<String> {
        self.active_model.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn record_models(&self, resp: &Value) {
        let found = extract_models(resp);
        if !found.is_empty() {
            *self.discovered_models.lock().unwrap_or_else(|e| e.into_inner()) = found;
        }
        let cur = resp["models"]["currentModelId"]
            .as_str()
            .or_else(|| {
                resp["configOptions"]
                    .as_array()
                    .and_then(|o| o.iter().find(|o| o["id"] == "model"))
                    .and_then(|o| o["currentValue"].as_str())
            })
            .map(str::trim)
            .filter(|m| !m.is_empty());
        if let Some(m) = cur {
            *self.active_model.lock().unwrap_or_else(|e| e.into_inner()) = Some(m.to_string());
        }
    }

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
                let s = McpServer::Stdio(
                    McpServerStdio::new(m.name.clone(), PathBuf::from(cmd)).args(args.to_vec()).env(env),
                );
                serde_json::to_value(s).ok()
            })
            .collect()
    }

    pub async fn new_session(&self) -> Result<SessionId> {
        let resp = self.session_new().await?;
        self.record_models(&resp);
        let mut sid =
            resp["sessionId"].as_str().ok_or_else(|| anyhow!("session/new returned no sessionId"))?.to_string();
        if let Some(m) = self.def.model.clone() {
            match self.apply_model(&sid, &m, &resp).await {
                Ok(()) => {}
                Err(e) if self.kind == Kind::Claude && resp.get("models").is_none_or(Value::is_null) => {
                    if !self.cwd_is_owned() {
                        return Err(self
                            .fatal(anyhow!("{e}; cannot set the model for {} outside swarm's data dir", self.def.id)));
                    }
                    eprintln!("swarm: {} model -> `{m}` via <cwd>/.claude/settings.json ({e:#})", self.def.id);
                    let dir = self.cwd.join(".claude");
                    std::fs::create_dir_all(&dir)?;
                    std::fs::write(dir.join("settings.json"), json!({ "model": m }).to_string())?;
                    let resp = self.session_new().await?;
                    sid = resp["sessionId"]
                        .as_str()
                        .ok_or_else(|| anyhow!("session/new returned no sessionId"))?
                        .to_string();
                }
                Err(e) => return Err(self.fatal(e)),
            }
        }
        self.apply_effort(&sid, &resp).await;
        self.apply_read_only(&sid, &resp).await?;
        *self.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(sid.clone());
        Ok(sid)
    }

    /// Best-effort ACP reasoning/thought-level config option sync (non-fatal if the agent or model
    /// does not expose a thought_level / reasoning_effort config option).
    async fn apply_effort(&self, sid: &str, resp: &Value) {
        let Some(effort) = self.def.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        let Some(opts) = resp["configOptions"].as_array() else {
            return;
        };
        let Some(opt) = opts.iter().find(|o| {
            let id = o["id"].as_str().unwrap_or("").to_lowercase();
            let cat = o["category"].as_str().unwrap_or("").to_lowercase();
            matches!(id.as_str(), "reasoning_effort" | "effort" | "thought_level" | "thinking_effort")
                || cat == "thought_level"
        }) else {
            return;
        };
        let Some(cfg_id) = opt["id"].as_str() else { return };
        if opt["currentValue"].as_str().is_some_and(|v| v.eq_ignore_ascii_case(effort)) {
            return;
        }
        eprintln!("swarm: {} effort -> `{effort}` via session/set_config_option({cfg_id})", self.def.id);
        if let Ok(req) = UntypedMessage::new(
            "session/set_config_option",
            json!({ "sessionId": sid, "configId": cfg_id, "value": effort }),
        ) {
            let _ = self.call_typed(req, Some(self.opts.startup_timeout), "session/set_config_option").await;
        }
    }

    async fn apply_read_only(&self, sid: &str, resp: &Value) -> Result<()> {
        if !self.opts.read_only {
            return Ok(());
        }
        let ids: Vec<&str> = resp["modes"]["availableModes"]
            .as_array()
            .map(|a| a.iter().filter_map(|m| m["id"].as_str()).collect())
            .unwrap_or_default();
        let Some(mode) = READ_ONLY_MODES.iter().find(|m| ids.contains(m)) else {
            return Ok(());
        };
        if resp["modes"]["currentModeId"].as_str() == Some(mode) {
            return Ok(());
        }
        eprintln!("swarm: {} session -> mode `{mode}`", self.def.id);
        let req = UntypedMessage::new("session/set_mode", json!({ "sessionId": sid, "modeId": mode }))
            .map_err(|e| anyhow!("{e:?}"))?;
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
        self.apply_effort(&id.to_string(), &resp).await;
        self.apply_read_only(&id.to_string(), &resp).await?;
        *self.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(id);
        Ok(())
    }

    fn cwd_is_owned(&self) -> bool {
        let data = std::fs::canonicalize(crate::paths::data_dir()).unwrap_or_else(|_| crate::paths::data_dir());
        let cwd = std::fs::canonicalize(&self.cwd).unwrap_or_else(|_| self.cwd.clone());
        cwd.starts_with(data)
    }

    async fn apply_model(&self, sid: &str, model: &str, resp: &Value) -> Result<()> {
        match self.kind {
            Kind::Copilot | Kind::Codex => Ok(()),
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
                    *self.active_model.lock().unwrap_or_else(|e| e.into_inner()) = Some(pick.to_string());
                    return Ok(());
                }
                eprintln!("swarm: {} model -> `{pick}` via session/set_model", self.def.id);
                let req = UntypedMessage::new("session/set_model", json!({ "sessionId": sid, "modelId": pick }))
                    .map_err(|e| anyhow!("{e:?}"))?;
                self.call_typed(req, Some(self.opts.startup_timeout), "session/set_model").await?;
                *self.active_model.lock().unwrap_or_else(|e| e.into_inner()) = Some(pick.to_string());
                Ok(())
            }
            Kind::Agy | Kind::OpenCode | Kind::Other => {
                let avail = extract_models(resp);
                let pick = crate::agent::resolve_model(model, &avail).unwrap_or_else(|| model.to_string());
                let current = resp["configOptions"]
                    .as_array()
                    .and_then(|o| o.iter().find(|o| o["id"] == "model"))
                    .and_then(|o| o["currentValue"].as_str());
                if current == Some(pick.as_str()) {
                    eprintln!("swarm: {} model `{pick}` already current", self.def.id);
                    *self.active_model.lock().unwrap_or_else(|e| e.into_inner()) = Some(pick);
                    return Ok(());
                }
                eprintln!("swarm: {} model -> `{pick}` via session/set_config_option", self.def.id);
                let req = UntypedMessage::new(
                    "session/set_config_option",
                    json!({ "sessionId": sid, "configId": "model", "value": pick }),
                )
                .map_err(|e| anyhow!("{e:?}"))?;
                self.call_typed(req, Some(self.opts.startup_timeout), "session/set_config_option").await.with_context(
                    || {
                        if avail.is_empty() {
                            format!("setting model `{pick}` on {}", self.def.id)
                        } else {
                            format!("setting model `{pick}` on {} (available: {})", self.def.id, avail.join(", "))
                        }
                    },
                )?;
                *self.active_model.lock().unwrap_or_else(|e| e.into_inner()) = Some(pick);
                Ok(())
            }
        }
    }

    pub async fn prompt(&self, text: String) -> Result<()> {
        let sid = self.session_id().ok_or_else(|| anyhow!("no session: call new_session or load_session first"))?;
        let req = PromptRequest::new(
            agent_client_protocol::v1::schema::SessionId::from(sid),
            vec![ContentBlock::Text(TextContent::new(text))],
        );
        self.shared.open_tools.lock().unwrap_or_else(|e| e.into_inner()).clear();
        *self.shared.last_usage_update.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let stale = self.stale_turn.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(stale) = stale {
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
                            let upd = self.shared.last_usage_update.lock().unwrap_or_else(|e| e.into_inner()).take();
                            let mut emitted = false;
                            if let Ok(v) = serde_json::to_value(&resp) {
                                let u = v.get("usage").or_else(|| v.pointer("/_meta/usage"));
                                if let Some(u) = u.and_then(Value::as_object) {
                                    let inp = u.get("inputTokens").or_else(|| u.get("input_tokens")).and_then(Value::as_u64).unwrap_or(0);
                                    let cr = u
                                        .get("cachedReadTokens")
                                        .or_else(|| u.get("cachedInputTokens"))
                                        .or_else(|| u.get("cache_read_input_tokens"))
                                        .and_then(Value::as_u64)
                                        .unwrap_or(0);
                                    let out = u.get("outputTokens").or_else(|| u.get("output_tokens")).and_then(Value::as_u64).unwrap_or(0);
                                    let total = u.get("totalTokens").or_else(|| u.get("total_tokens")).and_then(Value::as_u64).unwrap_or(inp + cr + out);
                                    let cost = u
                                        .get("costUsd")
                                        .or_else(|| u.get("total_cost_usd"))
                                        .and_then(Value::as_f64)
                                        .unwrap_or_else(|| upd.map(|(_, c)| c).unwrap_or(0.0));
                                    if total > 0 || cost > 0.0 {
                                        self.shared.emit(AgentEvent::Usage {
                                            total_tokens: total,
                                            cached_tokens: cr,
                                            output_tokens: out,
                                            cost_usd: cost,
                                            cumulative: false,
                                        });
                                        emitted = true;
                                    }
                                }
                            }
                            if !emitted {
                                if let Some((used, cost)) = upd {
                                    if used > 0 || cost > 0.0 {
                                        self.shared.emit(AgentEvent::Usage {
                                            total_tokens: used,
                                            cached_tokens: 0,
                                            output_tokens: 0,
                                            cost_usd: cost,
                                            cumulative: true,
                                        });
                                    }
                                }
                            }
                            self.shared.emit(AgentEvent::TurnEnded { stop_reason: super::TransportStop::from_provider(enum_str(&resp.stop_reason)) });
                            Ok(())
                        }
                        Err(e) if is_auth_error(&e) => Err(self.fatal(anyhow!("{}", rpc_err_text(&e)))),
                        Err(e) => {
                            let msg = rpc_err_text(&e);
                            self.shared.emit(AgentEvent::Error(msg.clone()));
                            self.shared.emit(AgentEvent::TurnEnded { stop_reason: super::TransportStop::Failed });
                            Err(anyhow!(msg))
                        }
                    };
                }
                _ = wait_exit(&mut exited) => {
                    bail!("agent exited during the turn{}", tail_suffix(&self.shared.stderr_text()));
                }
                _ = tokio::time::sleep(wait) => {
                    if !self.shared.pending_perms.lock().unwrap_or_else(|e| e.into_inner()).is_empty() || !self.shared.open_tools.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                        self.shared.touch();
                        continue;
                    }
                    if self.shared.idle_for() >= idle {
                        self.shared.in_turn.store(false, Ordering::SeqCst);
                        self.cancel();
                        let limit = self.opts.startup_timeout;
                        *self.stale_turn.lock().unwrap_or_else(|e| e.into_inner()) = Some(tokio::spawn(async move {
                            let _ = tokio::time::timeout(limit, fut).await;
                        }));
                        let msg = format!("no activity from {} for {}s, turn ended", self.def.id, idle.as_secs());
                        self.shared.emit(AgentEvent::Error(msg.clone()));
                        self.shared.emit(AgentEvent::TurnEnded { stop_reason: super::TransportStop::TimedOut });
                        bail!(msg);
                    }
                }
            }
        }
    }

    pub fn supports_steer(&self) -> bool {
        false
    }

    pub async fn steer(&self, _text: &str) -> Result<()> {
        bail!("mid-turn steering is not supported over ACP")
    }

    pub fn cancel(&self) {
        if let Some(sid) = self.session_id() {
            let _ = self
                .conn
                .send_notification(CancelNotification::new(agent_client_protocol::v1::schema::SessionId::from(sid)));
        }
    }

    pub fn respond_permission(&self, id: &str, allow: bool) -> Result<()> {
        let f = self
            .shared
            .pending_perms
            .lock()
            .unwrap()
            .remove(id)
            .ok_or_else(|| anyhow!("no pending permission {id}"))?;
        f(allow);
        Ok(())
    }

    pub async fn shutdown(&self) {
        self.shared.shutting_down.store(true, Ordering::Relaxed);
        if let Some(s) = self.stop.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = s.send(());
        }
        unsafe { libc::killpg(self.pid, libc::SIGTERM) };
        let mut ex = self.exited.clone();
        if tokio::time::timeout(Duration::from_secs(2), wait_exit(&mut ex)).await.is_err() {
            unsafe { libc::killpg(self.pid, libc::SIGKILL) };
        }
    }

    async fn call_typed<R: JsonRpcRequest>(
        &self,
        req: R,
        timeout: Option<Duration>,
        what: &str,
    ) -> Result<R::Response> {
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

    fn fatal(&self, e: anyhow::Error) -> anyhow::Error {
        let msg = format!("{e:#}");
        if !self.shared.shutting_down.swap(true, Ordering::Relaxed) {
            self.shared.emit_exited(Some(msg.clone()));
            if let Some(s) = self.stop.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = s.send(());
            }
            unsafe { libc::killpg(self.pid, libc::SIGTERM) };
        }
        anyhow!(msg)
    }
}

impl Drop for AcpDriver {
    fn drop(&mut self) {
        drop_process_group(self.pid, &self.shared.shutting_down, &self.exited);
    }
}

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
    use super::super::*;

    fn fake(mode: &str) -> HarnessDef {
        HarnessDef {
            id: format!("fake-{mode}"),
            name: "Fake".into(),
            protocol: None,
            command: vec![concat!(env!("CARGO_MANIFEST_DIR"), "/tests/e2e/fake-acp-agent.py").into()],
            model: None,
            effort: None,
            models: Vec::new(),
            color: "#000000".into(),
            coordinator: false,
            env: [("FAKE_MODE".to_string(), mode.to_string())].into_iter().collect(),
            base_harness: None,
            host: None,
            remote_dir: None,
            remote_path: None,
            gated_writes: None,
        }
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
}

/// `--help` output per (program, base args, binary mtime), so a CLI upgrade re-probes.
static HELP_CACHE: std::sync::LazyLock<Mutex<HashMap<String, Option<String>>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

async fn help_text(prog: &str, base_args: &[String], env: &BTreeMap<String, String>) -> Option<String> {
    let mtime = which_path(prog)
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let key = format!("{prog}\0{}\0{mtime}", base_args.join("\0"));
    if let Some(v) = HELP_CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return v.clone();
    }
    let mut c = tokio::process::Command::new(prog);
    c.args(base_args).arg("--help").envs(env).stdin(std::process::Stdio::null()).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(10), c.output()).await.ok().and_then(|r| r.ok());
    let text = out.map(|o| {
        let mut t = String::from_utf8_lossy(&o.stdout).into_owned();
        t.push('\n');
        t.push_str(&String::from_utf8_lossy(&o.stderr));
        t
    });
    // a help page that lists no long flags at all is not trustworthy evidence
    let text = text.filter(|t| t.contains("--"));
    HELP_CACHE.lock().unwrap_or_else(|e| e.into_inner()).insert(key, text.clone());
    text
}

fn which_path(prog: &str) -> Option<std::path::PathBuf> {
    if prog.contains('/') {
        return Some(prog.into());
    }
    std::env::var_os("PATH").and_then(|paths| std::env::split_paths(&paths).map(|d| d.join(prog)).find(|p| p.is_file()))
}

/// Whether `help` documents the long flag `name` (exact token, not a prefix of a longer flag).
fn help_lists_flag(help: &str, name: &str) -> bool {
    help.match_indices(name).any(|(i, _)| {
        let before_ok = i == 0 || !help[..i].ends_with(|c: char| c.is_alphanumeric() || c == '-' || c == '_');
        let after = &help[i + name.len()..];
        before_ok && !after.starts_with(|c: char| c.is_alphanumeric() || c == '-' || c == '_')
    })
}

/// Remove long flags swarm appended that the installed CLI no longer documents, so a vendor CLI
/// change degrades a feature (with a log line) instead of killing the agent at startup.
/// User-configured `command` args are never touched. If `--help` can't be read, nothing changes.
async fn drop_unsupported_flags(
    id: &str,
    prog: &str,
    base_args: &[String],
    args: Vec<String>,
    env: &BTreeMap<String, String>,
) -> Vec<String> {
    if args.len() <= base_args.len() {
        return args;
    }
    let Some(help) = help_text(prog, base_args, env).await else { return args };
    filter_flags(id, &help, base_args.len(), args)
}

fn filter_flags(id: &str, help: &str, keep: usize, args: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = args[..keep].to_vec();
    let added = &args[keep..];
    let mut i = 0;
    while i < added.len() {
        let tok = &added[i];
        if let Some(stripped) = tok.strip_prefix("--") {
            let name = format!("--{}", stripped.split('=').next().unwrap_or(""));
            if !help_lists_flag(help, &name) {
                let takes_value = !tok.contains('=') && added.get(i + 1).is_some_and(|n| !n.starts_with('-'));
                let dropped = if takes_value { format!("{tok} {}", added[i + 1]) } else { tok.clone() };
                eprintln!(
                    "swarm: {id}: `{prog_flag}` is not supported by the installed CLI; skipping it",
                    prog_flag = dropped
                );
                i += if takes_value { 2 } else { 1 };
                continue;
            }
        }
        out.push(tok.clone());
        i += 1;
    }
    out
}

#[cfg(test)]
mod flag_probe_tests {
    use super::*;

    const AGY_ACP_HELP: &str =
        "Flags:\n  --add-dir   Add a directory\n  --dangerously-skip-permissions    Auto-approve\n  \
        --include-default-customizations  Include default customizations (default true)\n";

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn drops_flags_the_cli_does_not_document() {
        let args =
            v(&["acp", "--effort", "high", "--include-default-customizations=false", "--dangerously-skip-permissions"]);
        assert_eq!(
            filter_flags("agy", AGY_ACP_HELP, 1, args),
            v(&["acp", "--include-default-customizations=false", "--dangerously-skip-permissions"])
        );
    }

    #[test]
    fn never_touches_configured_args_or_short_flags() {
        let args = v(&["acp", "--bogus-user-flag", "-c", "model=\"x\""]);
        assert_eq!(filter_flags("agy", AGY_ACP_HELP, 2, args.clone()), args);
    }

    #[test]
    fn flag_match_is_exact() {
        assert!(help_lists_flag("  --effort  level", "--effort"));
        assert!(!help_lists_flag("  --effort-level  x", "--effort"));
        assert!(!help_lists_flag("  --no-effort", "--effort"));
    }
}
