//! Native Codex driver: speaks `codex app-server --listen stdio://` NDJSON JSON-RPC
//! directly with zero third-party ACP adapter or Node.js runtime.
//!
//! Verified in Phase 0 (`docs/spike-results-native.md`):
//! - `initialize` + `initialized` + `model/list`
//! - `thread/start` / `thread/resume` with native `sandbox` & `approvalPolicy`
//! - `turn/start` / `turn/interrupt`
//! - Structured approvals: `mcpServer/elicitation/request` (`{"action":"accept"|"decline"}`)
//!   and `item/commandExecution/requestApproval` / `item/fileChange/requestApproval`
//!   (`{"decision":"accept"|"decline"}`)

use super::{
    build_spawn_command, decide, drop_process_group, fatal_teardown, idle_since, is_auth_text, is_swarm_tool_name,
    prepare_mcp, tail_suffix, touch_activity, wait_exit, write_ndjson, AgentEvent, AgentOptions, McpServerSpec,
    OwnerCheck, PermReply, PermRequest, Permissions, SessionId,
};
use crate::config::HarnessDef;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncBufReadExt;
use tokio::process::ChildStdin;
use tokio::sync::{broadcast, oneshot, watch};

struct Shared {
    events: broadcast::Sender<AgentEvent>,
    started: Instant,
    last_activity: AtomicU64,
    in_turn: AtomicBool,
    exit_emitted: AtomicBool,
    shutting_down: AtomicBool,
    permissions: Permissions,
    owner: Option<OwnerCheck>,
    /// provider retries reported during the current turn
    retries: AtomicU64,
    /// Paths of `fileChange` items seen in `item/started`, by item id (for edit approvals).
    change_paths: Mutex<HashMap<String, Vec<PathBuf>>>,
    pending_perms: Mutex<HashMap<String, PermReply>>,
    perm_seq: AtomicU64,
    open_tools: Mutex<HashSet<String>>,
    tool_titles: Mutex<HashMap<String, String>>,
    /// True once at least one `agentMessage` item has emitted text in the current turn.
    had_agent_msg: AtomicBool,
    /// True if any `item/agentMessage/delta` arrived for the active `agentMessage` item.
    got_delta_for_item: AtomicBool,
    turn_done: Mutex<Option<oneshot::Sender<(String, Option<String>)>>>,
    active_turn_id: Mutex<Option<String>>,
    stderr_tail: Mutex<VecDeque<String>>,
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
}

struct TurnGuard<'a>(&'a Shared);
impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        self.0.in_turn.store(false, Ordering::SeqCst);
        *self.0.turn_done.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.0.active_turn_id.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

pub struct CodexDriver {
    def: HarnessDef,
    cwd: PathBuf,
    opts: AgentOptions,
    stdin: Arc<tokio::sync::Mutex<ChildStdin>>,
    next_id: AtomicU64,
    pending_rpc: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>,
    shared: Arc<Shared>,
    exited: watch::Receiver<bool>,
    pid: i32,
    session: Mutex<Option<SessionId>>,
    discovered_models: Mutex<Vec<String>>,
    active_model: Mutex<Option<String>>,
}

impl CodexDriver {
    pub async fn spawn_with(
        def: &HarnessDef,
        cwd: &Path,
        mcp: Vec<McpServerSpec>,
        opts: AgentOptions,
    ) -> Result<CodexDriver> {
        let (prog, base_args) =
            def.command.split_first().ok_or_else(|| anyhow!("harness {} has an empty command", def.id))?;
        let (mcp, remote_mcp_sock) = prepare_mcp(def, mcp);
        let mut args: Vec<String> = base_args.to_vec();
        if let Some(e) = def.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !args.iter().any(|a| a.contains("model_reasoning_effort")) {
                args.push("-c".into());
                args.push(format!("model_reasoning_effort=\"{e}\""));
            }
        }
        // Attach stdio MCP servers via Codex's `-c mcp_servers.<name>=...` config overrides.
        for m in &mcp {
            if let Some(cfg_arg) = format_mcp_toml_override(m) {
                args.push("-c".into());
                args.push(cfg_arg);
            }
        }

        let empty_env = std::collections::BTreeMap::new();
        let mut cmd = build_spawn_command(def, cwd, prog, &args, &empty_env, &[], remote_mcp_sock.as_deref());
        let mut child = cmd.spawn().with_context(|| format!("spawning {} ({})", def.id, def.command.join(" ")))?;
        let pid = child.id().ok_or_else(|| anyhow!("codex exited immediately"))? as i32;
        let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take().unwrap()));
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();

        let (events, _) = broadcast::channel(1024);
        let shared = Arc::new(Shared {
            events,
            started: Instant::now(),
            last_activity: AtomicU64::new(0),
            in_turn: AtomicBool::new(false),
            exit_emitted: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            permissions: opts.permissions,
            owner: opts.owner.clone(),
            change_paths: Mutex::new(HashMap::new()),
            retries: AtomicU64::new(0),
            pending_perms: Mutex::new(HashMap::new()),
            perm_seq: AtomicU64::new(0),
            open_tools: Mutex::new(HashSet::new()),
            tool_titles: Mutex::new(HashMap::new()),
            had_agent_msg: AtomicBool::new(false),
            got_delta_for_item: AtomicBool::new(false),
            turn_done: Mutex::new(None),
            active_turn_id: Mutex::new(None),
            stderr_tail: Mutex::new(VecDeque::new()),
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

        let pending_rpc: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let p_read = pending_rpc.clone();
        let sh_read = shared.clone();
        let stdin_read = stdin.clone();
        tokio::spawn(async move {
            let mut lines = tokio::io::BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let method = v.get("method").and_then(Value::as_str);
                let has_id = v.get("id").is_some();
                match (method, has_id) {
                    (Some(m), true) => {
                        // ServerRequest (approval / elicitation)
                        let req_id = v["id"].clone();
                        let params = v.get("params").cloned().unwrap_or(Value::Null);
                        handle_server_request(&sh_read, &stdin_read, req_id, m, &params);
                    }
                    (Some(m), false) => {
                        // ServerNotification
                        let params = v.get("params").cloned().unwrap_or(Value::Null);
                        handle_notification(&sh_read, m, &params);
                    }
                    (None, true) => {
                        // Response to our ClientRequest
                        if let Some(id) = v["id"].as_u64() {
                            if let Some(tx) = p_read.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
                                if let Some(err) = v.get("error") {
                                    let msg =
                                        err["message"].as_str().map(str::to_owned).unwrap_or_else(|| err.to_string());
                                    let _ = tx.send(Err(anyhow!("{msg}")));
                                } else {
                                    let _ = tx.send(Ok(v.get("result").cloned().unwrap_or(Value::Null)));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        });

        let d = CodexDriver {
            def: def.clone(),
            cwd: cwd.to_path_buf(),
            opts,
            stdin,
            next_id: AtomicU64::new(1),
            pending_rpc,
            shared,
            exited,
            pid,
            session: Mutex::new(None),
            discovered_models: Mutex::new(Vec::new()),
            active_model: Mutex::new(def.model.clone()),
        };

        d.call(
            "initialize",
            json!({
                "clientInfo": { "name": "swarm", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": { "experimentalApi": true }
            }),
            d.opts.startup_timeout,
        )
        .await
        .map_err(|e| d.fatal(e))?;
        let _ = d.notify("initialized", Value::Null).await;

        // Best-effort live model discovery (non-fatal)
        if let Ok(ml) = d.call("model/list", json!({}), Duration::from_secs(10)).await {
            let mut found = Vec::new();
            for item in ml["data"].as_array().into_iter().flatten() {
                if let Some(id) = item["id"].as_str().or_else(|| item["model"].as_str()) {
                    if !id.is_empty() && !found.iter().any(|x| x == id) {
                        found.push(id.to_string());
                    }
                }
            }
            if !found.is_empty() {
                *d.discovered_models.lock().unwrap_or_else(|e| e.into_inner()) = found;
            }
        }

        Ok(d)
    }

    pub fn events(&self) -> broadcast::Receiver<AgentEvent> {
        self.shared.events.subscribe()
    }

    pub fn supports_load(&self) -> bool {
        true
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

    pub fn pid(&self) -> i32 {
        self.pid
    }

    pub fn has_exited(&self) -> bool {
        *self.exited.borrow() || self.shared.shutting_down.load(Ordering::Relaxed)
    }

    fn sandbox_and_approval(&self) -> (&'static str, &'static str) {
        sandbox_and_approval_for(&self.opts)
    }

    pub async fn new_session(&self) -> Result<SessionId> {
        let (sandbox, approval) = self.sandbox_and_approval();
        let mut params = json!({
            "cwd": self.cwd,
            "sandbox": sandbox,
            "approvalPolicy": approval,
        });
        if let Some(m) = &self.def.model {
            params["model"] = json!(m);
        }
        let resp = self.call("thread/start", params, self.opts.startup_timeout).await.map_err(|e| self.fatal(e))?;
        let sid = resp["thread"]["id"]
            .as_str()
            .ok_or_else(|| self.fatal(anyhow!("codex thread/start returned no thread.id")))?
            .to_string();
        if let Some(m) =
            resp["model"].as_str().or_else(|| resp["thread"]["model"].as_str()).map(str::trim).filter(|m| !m.is_empty())
        {
            *self.active_model.lock().unwrap_or_else(|e| e.into_inner()) = Some(m.to_string());
        }
        *self.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(sid.clone());
        Ok(sid)
    }

    pub async fn load_session(&self, id: SessionId) -> Result<()> {
        let (sandbox, approval) = self.sandbox_and_approval();
        let mut params = json!({
            "threadId": id,
            "cwd": self.cwd,
            "sandbox": sandbox,
            "approvalPolicy": approval,
        });
        if let Some(m) = &self.def.model {
            params["model"] = json!(m);
        }
        if let Some(e) = self.def.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            params["effort"] = json!(e);
        }
        let resp = self.call("thread/resume", params, self.opts.startup_timeout).await?;
        if let Some(m) =
            resp["model"].as_str().or_else(|| resp["thread"]["model"].as_str()).map(str::trim).filter(|m| !m.is_empty())
        {
            *self.active_model.lock().unwrap_or_else(|e| e.into_inner()) = Some(m.to_string());
        }
        *self.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(id);
        Ok(())
    }

    pub async fn prompt(&self, text: String) -> Result<()> {
        let tid = self.session_id().ok_or_else(|| anyhow!("no session: call new_session or load_session first"))?;
        self.shared.open_tools.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.shared.tool_titles.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.shared.had_agent_msg.store(false, Ordering::SeqCst);
        self.shared.got_delta_for_item.store(false, Ordering::SeqCst);
        self.shared.retries.store(0, Ordering::SeqCst);

        let (done_tx, mut done_rx) = oneshot::channel();
        *self.shared.turn_done.lock().unwrap_or_else(|e| e.into_inner()) = Some(done_tx);
        self.shared.in_turn.store(true, Ordering::SeqCst);
        let _guard = TurnGuard(&self.shared);
        self.shared.touch();

        let mut params = json!({
            "threadId": tid,
            "input": [{ "type": "text", "text": text }],
        });
        if let Some(m) = &self.def.model {
            params["model"] = json!(m);
        }
        if let Some(e) = self.def.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            params["effort"] = json!(e);
        }
        match self.call("turn/start", params, self.opts.startup_timeout).await {
            Ok(resp) => {
                if let Some(turn_id) = resp["turn"]["id"].as_str() {
                    *self.shared.active_turn_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(turn_id.to_string());
                }
            }
            Err(e) => {
                let msg = format!("{e:#}");
                if is_auth_text(&msg) {
                    return Err(self.fatal(anyhow!(msg)));
                }
                self.shared.emit(AgentEvent::Error(msg.clone()));
                self.shared.emit(AgentEvent::TurnEnded { stop_reason: super::TransportStop::Failed });
                return Err(anyhow!(msg));
            }
        }

        let mut exited = self.exited.clone();
        let idle = self.opts.turn_idle_timeout;
        loop {
            let wait = idle.saturating_sub(self.shared.idle_for());
            tokio::select! {
                res = &mut done_rx => {
                    return match res {
                        Ok((status, None)) => {
                            self.shared.emit(AgentEvent::TurnEnded { stop_reason: super::TransportStop::from_provider(status) });
                            Ok(())
                        }
                        Ok((_, Some(err))) if is_auth_text(&err) => Err(self.fatal(anyhow!(err))),
                        Ok((_, Some(err))) => {
                            self.shared.emit(AgentEvent::Error(err.clone()));
                            self.shared.emit(AgentEvent::TurnEnded { stop_reason: super::TransportStop::Failed });
                            Err(anyhow!(err))
                        }
                        Err(_) => {
                            bail!("agent turn channel closed{}", tail_suffix(&self.shared.stderr_text()));
                        }
                    };
                }
                _ = wait_exit(&mut exited) => {
                    bail!("agent exited during the turn{}", tail_suffix(&self.shared.stderr_text()));
                }
                _ = tokio::time::sleep(wait) => {
                    if !self.shared.pending_perms.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
                        || !self.shared.open_tools.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
                    {
                        self.shared.touch();
                        continue;
                    }
                    if self.shared.idle_for() >= idle {
                        self.shared.in_turn.store(false, Ordering::SeqCst);
                        self.cancel();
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
        true
    }

    pub async fn steer(&self, text: &str) -> Result<()> {
        if !self.shared.in_turn.load(Ordering::SeqCst) || self.has_exited() {
            bail!("no active turn to steer");
        }
        let tid = self.session_id().ok_or_else(|| anyhow!("no active session"))?;
        let turn_id = self
            .shared
            .active_turn_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| anyhow!("no active turn id"))?;
        self.call(
            "turn/steer",
            json!({
                "threadId": tid,
                "expectedTurnId": turn_id,
                "input": [{ "type": "text", "text": text }],
            }),
            Duration::from_secs(10),
        )
        .await?;
        self.shared.touch();
        Ok(())
    }

    pub fn cancel(&self) {
        let Some(tid) = self.session_id() else { return };
        let Some(turn_id) = self.shared.active_turn_id.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            return;
        };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let stdin = self.stdin.clone();
        tokio::spawn(async move {
            let _ = write_ndjson(
                &stdin,
                &json!({ "id": id, "method": "turn/interrupt", "params": { "threadId": tid, "turnId": turn_id } }),
            )
            .await;
        });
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
        unsafe { libc::killpg(self.pid, libc::SIGTERM) };
        let mut ex = self.exited.clone();
        if tokio::time::timeout(Duration::from_secs(2), wait_exit(&mut ex)).await.is_err() {
            unsafe { libc::killpg(self.pid, libc::SIGKILL) };
        }
    }

    async fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending_rpc.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        let msg = if params.is_null() {
            json!({ "id": id, "method": method })
        } else {
            json!({ "id": id, "method": method, "params": params })
        };
        write_ndjson(&self.stdin, &msg).await?;
        let mut exited = self.exited.clone();
        tokio::select! {
            r = tokio::time::timeout(timeout, rx) => match r {
                Ok(Ok(Ok(v))) => Ok(v),
                Ok(Ok(Err(e))) => Err(e),
                Ok(Err(_)) => Err(anyhow!("codex closed during {method}{}", tail_suffix(&self.shared.stderr_text()))),
                Err(_) => {
                    self.pending_rpc.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                    Err(anyhow!("{method} timed out after {}s", timeout.as_secs()))
                }
            },
            _ = wait_exit(&mut exited) => {
                self.pending_rpc.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                Err(anyhow!("agent exited during {method}{}", tail_suffix(&self.shared.stderr_text())))
            }
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let msg =
            if params.is_null() { json!({ "method": method }) } else { json!({ "method": method, "params": params }) };
        write_ndjson(&self.stdin, &msg).await
    }

    fn fatal(&self, e: anyhow::Error) -> anyhow::Error {
        fatal_teardown(self.pid, &self.shared.shutting_down, &self.shared.exit_emitted, &self.shared.events, e)
    }
}

impl Drop for CodexDriver {
    fn drop(&mut self) {
        drop_process_group(self.pid, &self.shared.shutting_down, &self.exited);
    }
}

fn sandbox_and_approval_for(opts: &AgentOptions) -> (&'static str, &'static str) {
    if opts.read_only
        || matches!(
            opts.permissions,
            Permissions::Coordinator | Permissions::Lead | Permissions::ReadOnly | Permissions::Deny
        )
    {
        ("read-only", "untrusted")
    } else if opts.permissions == Permissions::Ask {
        ("workspace-write", "untrusted")
    } else {
        // Normal worker threads run in their own git worktree with `permission_policy = "auto"`:
        // give full host access (Nix daemon, Unix sockets, QEMU, git push, gh) matching Claude/ACP.
        ("danger-full-access", "never")
    }
}

/// Format an `McpServerSpec` into Codex's `-c mcp_servers.<name>={...}` TOML inline table.
fn format_mcp_toml_override(m: &McpServerSpec) -> Option<String> {
    let (cmd, args) = m.command.split_first()?;
    let q = |s: &str| serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""));
    let args_toml: Vec<String> = args.iter().map(|a| q(a)).collect();
    let mut parts = vec![format!("command={}", q(cmd)), format!("args=[{}]", args_toml.join(","))];
    if !m.env.is_empty() {
        let env_pairs: Vec<String> = m.env.iter().map(|(k, v)| format!("{}={}", q(k), q(v))).collect();
        parts.push(format!("env={{{}}}", env_pairs.join(",")));
    }
    if m.name == "swarm" || crate::mods::is_mod_mcp_name(&m.name) {
        // Swarm's own MCP shim and user-enabled token-saver mod MCPs (serena, context-mode,
        // context7) must not be blocked by Codex's `approvalPolicy="never"` on worker threads.
        parts.push("default_tools_approval_mode=\"approve\"".to_string());
    }
    Some(format!("mcp_servers.{}={{{}}}", m.name, parts.join(",")))
}

fn handle_server_request(
    sh: &Arc<Shared>,
    stdin: &Arc<tokio::sync::Mutex<ChildStdin>>,
    req_id: Value,
    method: &str,
    params: &Value,
) {
    sh.touch();
    let is_elicitation = method == "mcpServer/elicitation/request";
    let preq = if is_elicitation {
        let tool = params["_meta"]["tool_name"].as_str().unwrap_or("");
        if is_swarm_tool_name(tool) {
            PermRequest { kind: Some("other".into()), title: tool.to_string(), ..Default::default() }
        } else {
            let title = if tool.is_empty() { "MCP tool".to_string() } else { format!("MCP {tool}") };
            PermRequest { kind: Some("other".into()), title, ..Default::default() }
        }
    } else if matches!(method, "item/commandExecution/requestApproval" | "execCommandApproval") {
        let cmd = match &params["command"] {
            Value::String(c) => c.clone(),
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "),
            _ => params["parsedCmd"].as_str().unwrap_or("run command").to_string(),
        };
        PermRequest { kind: Some("execute".into()), title: cmd.clone(), command: Some(cmd), paths: vec![] }
    } else if matches!(method, "item/fileChange/requestApproval" | "applyPatchApproval") {
        let title = params["reason"].as_str().unwrap_or("edit files").to_string();
        let item_id = params["itemId"].as_str().or_else(|| params["callId"].as_str()).unwrap_or("");
        let mut paths =
            sh.change_paths.lock().unwrap_or_else(|e| e.into_inner()).get(item_id).cloned().unwrap_or_default();
        if paths.is_empty() {
            // legacy `applyPatchApproval` carries the changes map inline
            if let Some(m) = params["fileChanges"].as_object().or_else(|| params["changes"].as_object()) {
                paths = m.keys().map(PathBuf::from).collect();
            }
        }
        PermRequest { kind: Some("edit".into()), title, command: None, paths }
    } else {
        PermRequest { kind: None, title: method.to_string(), ..Default::default() }
    };
    let title = preq.title.clone();

    let stdin2 = stdin.clone();
    let reply = move |allow: bool| {
        let result = if is_elicitation {
            json!({ "action": if allow { "accept" } else { "decline" } })
        } else {
            json!({ "decision": if allow { "accept" } else { "decline" } })
        };
        tokio::spawn(async move {
            let _ = write_ndjson(&stdin2, &json!({ "id": req_id, "result": result })).await;
        });
    };

    match decide(sh.permissions, &preq, sh.owner.as_ref()) {
        None => {
            let id = format!("perm-{}", sh.perm_seq.fetch_add(1, Ordering::Relaxed) + 1);
            sh.pending_perms.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), Box::new(reply));
            sh.emit(AgentEvent::Permission { id, title });
        }
        Some(d) => {
            if sh.permissions != Permissions::Allow {
                eprintln!(
                    "swarm: codex {:?} {method} ({title}) → {}",
                    sh.permissions,
                    if d.allow { "allow" } else { "reject" }
                );
            }
            if !d.allow {
                // codex tells the model the call was "rejected"; the daemon steers the reason in
                sh.emit(AgentEvent::PolicyDenied { title, reason: d.reason });
            }
            reply(d.allow);
        }
    }
}

fn handle_notification(sh: &Shared, method: &str, params: &Value) {
    sh.touch();
    if !sh.in_turn.load(Ordering::SeqCst) {
        return;
    }
    match method {
        "item/started" => {
            let item = &params["item"];
            let kind = item["type"].as_str().unwrap_or("");
            let id = item["id"].as_str().unwrap_or("").to_string();
            match kind {
                "agentMessage" => {
                    sh.got_delta_for_item.store(false, Ordering::SeqCst);
                    if sh.had_agent_msg.load(Ordering::SeqCst) {
                        sh.emit(AgentEvent::Text("\n\n".into()));
                    }
                }
                "commandExecution" | "mcpToolCall" | "fileChange" => {
                    let title = item_title(kind, item);
                    if kind == "fileChange" && !id.is_empty() {
                        let paths: Vec<PathBuf> = item["changes"]
                            .as_array()
                            .map(|a| a.iter().filter_map(|c| c["path"].as_str().map(PathBuf::from)).collect())
                            .unwrap_or_default();
                        sh.change_paths.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), paths);
                    }
                    if !id.is_empty() {
                        sh.open_tools.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone());
                        sh.tool_titles.lock().unwrap_or_else(|e| e.into_inner()).insert(id, title.clone());
                    }
                    sh.emit(AgentEvent::ToolCall { title, status: "in_progress".into() });
                }
                _ => {}
            }
        }
        "item/agentMessage/delta" => {
            if let Some(d) = params["delta"].as_str() {
                if !d.is_empty() {
                    sh.had_agent_msg.store(true, Ordering::SeqCst);
                    sh.got_delta_for_item.store(true, Ordering::SeqCst);
                    sh.emit(AgentEvent::Text(d.to_string()));
                }
            }
        }
        "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
            if let Some(d) = params["delta"].as_str() {
                if !d.is_empty() {
                    sh.emit(AgentEvent::Thought(d.to_string()));
                }
            }
        }
        "item/completed" => {
            let item = &params["item"];
            let kind = item["type"].as_str().unwrap_or("");
            let id = item["id"].as_str().unwrap_or("");
            match kind {
                "agentMessage" => {
                    if !sh.got_delta_for_item.load(Ordering::SeqCst) {
                        if let Some(t) = item["text"].as_str().filter(|t| !t.is_empty()) {
                            sh.had_agent_msg.store(true, Ordering::SeqCst);
                            sh.emit(AgentEvent::Text(t.to_string()));
                        }
                    }
                }
                "commandExecution" | "mcpToolCall" | "fileChange" => {
                    if !id.is_empty() {
                        sh.open_tools.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
                    }
                    let title = sh
                        .tool_titles
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(id)
                        .unwrap_or_else(|| item_title(kind, item));
                    let failed =
                        item["status"].as_str() == Some("failed") || item.get("error").is_some_and(|e| !e.is_null());
                    sh.emit(AgentEvent::ToolCall { title, status: if failed { "failed" } else { "completed" }.into() });
                    if kind == "fileChange" {
                        emit_file_changes(sh, item);
                    }
                }
                _ => {}
            }
        }
        "thread/tokenUsage/updated" => {
            // `last` is the latest model request: its input is the live context size.
            // (`total` sums every request in the thread, re-sent context included.)
            let used = params["tokenUsage"]["last"]["inputTokens"].as_u64().unwrap_or(0);
            if used > 0 {
                let window = params["tokenUsage"]["modelContextWindow"].as_u64().filter(|w| *w > 0);
                sh.emit(AgentEvent::Context { used, window });
            }
            let tot = &params["tokenUsage"]["total"];
            let total = tot["totalTokens"].as_u64().unwrap_or(0);
            let cached = tot["cachedInputTokens"].as_u64().or_else(|| tot["cachedReadTokens"].as_u64()).unwrap_or(0);
            let out = tot["outputTokens"].as_u64().unwrap_or(0);
            if total > 0 {
                sh.emit(AgentEvent::Usage {
                    total_tokens: total,
                    cached_tokens: cached,
                    output_tokens: out,
                    cost_usd: 0.0,
                    cumulative: true,
                });
            }
        }
        "turn/completed" => {
            let status = params["turn"]["status"].as_str().unwrap_or("completed").to_string();
            let err = params["turn"]
                .get("error")
                .filter(|e| !e.is_null())
                .map(|e| e["message"].as_str().map(str::to_owned).unwrap_or_else(|| e.to_string()));
            let err = if status == "failed" && err.is_none() { Some("codex turn failed".to_string()) } else { err };
            if let Some(tx) = sh.turn_done.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = tx.send((status, err));
            }
        }
        "error" => {
            if let Some(msg) = params["error"]["message"].as_str().or_else(|| params["message"].as_str()) {
                eprintln!("swarm: codex notification error: {msg}");
                if params["willRetry"].as_bool() == Some(true) {
                    // stream disconnects / 5xx that codex retries by itself
                    let n = sh.retries.fetch_add(1, Ordering::SeqCst) + 1;
                    sh.emit(AgentEvent::Retrying { attempt: n as u32, message: msg.to_string() });
                }
            }
        }
        _ => {}
    }
}

fn item_title(kind: &str, item: &Value) -> String {
    match kind {
        "commandExecution" => item["command"]
            .as_str()
            .map(|c| {
                let short = strip_shell_wrapper(c);
                if short.chars().count() > 72 {
                    format!("{}…", short.chars().take(72).collect::<String>())
                } else {
                    short.to_string()
                }
            })
            .unwrap_or_else(|| "Run command".into()),
        "mcpToolCall" => item["tool"].as_str().unwrap_or("MCP tool").to_string(),
        "fileChange" => "Edit files".into(),
        _ => kind.to_string(),
    }
}

/// Codex runs every command as `<login shell> -lc '<cmd>'` (e.g. `/run/current-system/sw/bin/zsh -lc 'git status'`).
/// Strip that wrapper so the title shows the command itself.
fn strip_shell_wrapper(cmd: &str) -> &str {
    let c = cmd.trim();
    let Some((prog, rest)) = c.split_once(char::is_whitespace) else { return c };
    let base = prog.rsplit('/').next().unwrap_or(prog);
    if !matches!(base, "sh" | "bash" | "zsh" | "dash" | "fish" | "ksh") {
        return c;
    }
    let rest = rest.trim_start();
    let Some(inner) =
        ["-lc", "-c", "-l -c"].iter().find_map(|f| rest.strip_prefix(f).filter(|r| r.starts_with(char::is_whitespace)))
    else {
        return c;
    };
    let inner = inner.trim();
    for q in ['\'', '"'] {
        if let Some(s) = inner.strip_prefix(q).and_then(|s| s.strip_suffix(q)) {
            return s.trim();
        }
    }
    inner
}

fn emit_file_changes(sh: &Shared, item: &Value) {
    if let Some(changes) = item["changes"].as_array() {
        for ch in changes {
            let Some(path) = ch["path"].as_str() else { continue };
            let diff = ch["diff"].as_str().unwrap_or("");
            let (mut added, mut removed) = (0u32, 0u32);
            for line in diff.lines() {
                if line.starts_with('+') && !line.starts_with("+++") {
                    added += 1;
                } else if line.starts_with('-') && !line.starts_with("---") {
                    removed += 1;
                }
            }
            sh.emit(AgentEvent::FileEdit { path: PathBuf::from(path), added, removed });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::item_title;
    use crate::config::{HarnessDef, Protocol};
    use serde_json::json;

    /// Deterministic fake `codex app-server` mid-turn `turn/steer` contract test.
    #[tokio::test(flavor = "multi_thread")]
    async fn codex_native_mid_turn_steer() {
        let script = r#"
import json, sys
for line in sys.stdin:
    m = json.loads(line)
    mid = m.get("id")
    meth = m.get("method")
    if meth == "initialize":
        print(json.dumps({"id": mid, "result": {"userAgent": "fake-codex"}}), flush=True)
    elif meth == "model/list":
        print(json.dumps({"id": mid, "result": {"data": []}}), flush=True)
    elif meth == "thread/start":
        print(json.dumps({"id": mid, "result": {"thread": {"id": "th-99"}}}), flush=True)
    elif meth == "turn/start":
        print(json.dumps({"id": mid, "result": {"turn": {"id": "tu-7"}}}), flush=True)
        # Wait for turn/steer before completing the turn
    elif meth == "turn/steer":
        p = m.get("params") or {}
        ok = (p.get("threadId") == "th-99" and p.get("expectedTurnId") == "tu-7"
              and p.get("input") == [{"type": "text", "text": "also check dark mode"}])
        print(json.dumps({"id": mid, "result": {"turnId": "tu-7"}}), flush=True)
        print(json.dumps({"method": "item/started", "params": {"item": {"id": "m1", "type": "agentMessage"}}}), flush=True)
        print(json.dumps({"method": "item/agentMessage/delta", "params": {"delta": f"steered={ok}"}}), flush=True)
        print(json.dumps({"method": "item/completed", "params": {"item": {"id": "m1", "type": "agentMessage"}}}), flush=True)
        print(json.dumps({"method": "turn/completed", "params": {"turn": {"id": "tu-7", "status": "completed"}}}), flush=True)
"#;
        let def = HarnessDef {
            id: "fake-codex-steer".into(),
            name: "Fake Codex".into(),
            protocol: Some(Protocol::Codex),
            command: vec!["python3".into(), "-u".into(), "-c".into(), script.into()],
            model: None,
            effort: None,
            models: vec![],
            color: "#10a37f".into(),
            coordinator: false,
            env: Default::default(),
            base_harness: None,
            host: None,
            remote_dir: None,
            remote_path: None,
            gated_writes: None,
        };
        let (h, _) =
            AgentHandle::open(&def, &std::env::temp_dir(), vec![], AgentOptions::default(), None).await.unwrap();
        let h = std::sync::Arc::new(h);
        assert!(h.supports_steer());
        let mut rx = h.events();
        let h2 = h.clone();
        let turn_task = tokio::spawn(async move { h2.prompt("initial work".into()).await });
        // Poll briefly until the turn is active and steer succeeds
        let mut steered = false;
        for _ in 0..40 {
            if h.steer("also check dark mode").await.is_ok() {
                steered = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(steered, "turn/steer did not succeed");
        turn_task.await.unwrap().unwrap();
        let mut text = String::new();
        while let Ok(ev) = rx.try_recv() {
            if let AgentEvent::Text(t) = ev {
                text.push_str(&t);
            }
        }
        assert_eq!(text, "steered=True");
        h.shutdown().await;
    }

    #[test]
    fn command_titles_drop_the_login_shell_wrapper() {
        let t = |c: &str| item_title("commandExecution", &json!({ "command": c }));
        assert_eq!(t("/run/current-system/sw/bin/zsh -lc 'git status --short'"), "git status --short");
        assert_eq!(t("/bin/bash -lc \"rg -n foo src\""), "rg -n foo src");
        assert_eq!(t("bash -c ls"), "ls");
        assert_eq!(t("cargo test"), "cargo test");
        assert_eq!(t("zshrc-tool -lc x"), "zshrc-tool -lc x");
        // long titles are cut on a char boundary (a byte slice at 72 used to panic here)
        let long = format!("/usr/bin/zsh -lc 'echo {}→→→→'", "a".repeat(66));
        let got = t(&long);
        assert!(got.ends_with('…') && got.chars().count() == 73, "{got}");
    }

    #[test]
    fn sandbox_policy_matches_permission_mode() {
        assert_eq!(
            super::sandbox_and_approval_for(&AgentOptions { permissions: Permissions::Allow, ..Default::default() }),
            ("danger-full-access", "never")
        );
        assert_eq!(
            super::sandbox_and_approval_for(&AgentOptions { permissions: Permissions::Ask, ..Default::default() }),
            ("workspace-write", "untrusted")
        );
        assert_eq!(
            super::sandbox_and_approval_for(&AgentOptions {
                permissions: Permissions::ReadOnly,
                read_only: true,
                ..Default::default()
            }),
            ("read-only", "untrusted")
        );
        assert_eq!(
            super::sandbox_and_approval_for(&AgentOptions {
                permissions: Permissions::Coordinator,
                ..Default::default()
            }),
            ("read-only", "untrusted")
        );
    }

    #[test]
    fn swarm_mcp_override_auto_approves_tools() {
        let swarm =
            McpServerSpec { name: "swarm".into(), command: vec!["swarm".into(), "mcp-shim".into()], env: vec![] };
        let toml = super::format_mcp_toml_override(&swarm).unwrap();
        assert!(toml.contains("default_tools_approval_mode=\"approve\""), "got {toml}");

        let other = McpServerSpec { name: "external".into(), command: vec!["ext".into()], env: vec![] };
        let other_toml = super::format_mcp_toml_override(&other).unwrap();
        assert!(!other_toml.contains("default_tools_approval_mode"), "got {other_toml}");
    }

    /// Deterministic fake `codex app-server` contract test: verifies initialize, model/list,
    /// thread/start, coordinator MCP elicitation accept + commandExecution decline, and streaming.
    #[tokio::test(flavor = "multi_thread")]
    async fn codex_native_contract_coordinator_and_discovery() {
        let script = r#"
import json, sys
for line in sys.stdin:
    m = json.loads(line)
    mid = m.get("id")
    meth = m.get("method")
    if meth == "initialize":
        print(json.dumps({"id": mid, "result": {"userAgent": "fake-codex"}}), flush=True)
    elif meth == "model/list":
        print(json.dumps({"id": mid, "result": {"data": [{"id": "gpt-6-luna"}, {"id": "gpt-6.2-sol"}]}}), flush=True)
    elif meth == "thread/start":
        print(json.dumps({"id": mid, "result": {"thread": {"id": "th-42"}}}), flush=True)
    elif meth == "turn/start":
        print(json.dumps({"id": mid, "result": {"turn": {"id": "tu-1"}}}), flush=True)
        # 1. MCP elicitation for swarm tool -> coordinator must accept with action=accept
        print(json.dumps({"id": "srv-1", "method": "mcpServer/elicitation/request", "params": {"_meta": {"tool_name": "start_thread"}}}), flush=True)
        r1 = json.loads(sys.stdin.readline())
        ok_mcp = (r1.get("result") or {}).get("action") == "accept"
        # 2. Shell command approval -> coordinator must decline with decision=decline
        print(json.dumps({"id": "srv-2", "method": "item/commandExecution/requestApproval", "params": {"command": "rm -rf /"}}), flush=True)
        r2 = json.loads(sys.stdin.readline())
        ok_cmd = (r2.get("result") or {}).get("decision") == "decline"
        print(json.dumps({"method": "item/started", "params": {"item": {"id": "m1", "type": "agentMessage"}}}), flush=True)
        print(json.dumps({"method": "item/agentMessage/delta", "params": {"delta": f"mcp={ok_mcp} cmd={ok_cmd}"}}), flush=True)
        print(json.dumps({"method": "item/completed", "params": {"item": {"id": "m1", "type": "agentMessage"}}}), flush=True)
        print(json.dumps({"method": "turn/completed", "params": {"turn": {"id": "tu-1", "status": "completed"}}}), flush=True)
"#;
        let def = HarnessDef {
            id: "fake-codex-native".into(),
            name: "Fake Codex".into(),
            protocol: Some(Protocol::Codex),
            command: vec!["python3".into(), "-u".into(), "-c".into(), script.into()],
            model: Some("gpt-6-luna".into()),
            effort: None,
            models: vec![],
            color: "#10a37f".into(),
            coordinator: true,
            env: Default::default(),
            base_harness: None,
            host: None,
            remote_dir: None,
            remote_path: None,
            gated_writes: None,
        };
        let opts = AgentOptions { permissions: Permissions::Coordinator, ..Default::default() };
        let (h, fresh) = AgentHandle::open(&def, &std::env::temp_dir(), vec![], opts, None).await.unwrap();
        assert!(fresh);
        assert_eq!(h.session_id().as_deref(), Some("th-42"));
        assert_eq!(h.discovered_models(), vec!["gpt-6-luna", "gpt-6.2-sol"]);
        let mut rx = h.events();
        h.prompt("go".into()).await.unwrap();
        let mut text = String::new();
        while let Ok(ev) = rx.try_recv() {
            if let AgentEvent::Text(t) = ev {
                text.push_str(&t);
            }
        }
        assert_eq!(text, "mcp=True cmd=True");
        h.shutdown().await;
    }
}
