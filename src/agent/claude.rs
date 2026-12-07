//! Native Claude Code driver: speaks `claude --print --input-format stream-json
//! --output-format stream-json --verbose --include-partial-messages --permission-prompt-tool stdio`
//! directly with zero third-party ACP adapter or Node.js runtime.
//!
//! Verified in Phase 0 (`docs/spike-results-native.md`):
//! - `control_request { subtype: "initialize" }` for live model discovery
//! - `--model <m>`, `--resume <session_id>`, `--mcp-config <json> --strict-mcp-config`
//! - `--disallowedTools Bash,Edit,Write,NotebookEdit` for coordinator & read-only defense-in-depth
//! - Structured `can_use_tool` permission requests with exact `tool_name` + `input`
//! - Checks `result.is_error == true` (not only `subtype != "success"`) for quota/error detection

use super::{
    build_spawn_command, decide, drop_process_group, fatal_teardown, idle_since, is_auth_text, is_swarm_tool_name,
    line_delta, prepare_mcp, tail_suffix, touch_activity, wait_exit, write_ndjson, AgentEvent, AgentOptions,
    McpServerSpec, OwnerCheck, PermReply, PermRequest, Permissions, SessionId,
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
    pending_perms: Mutex<HashMap<String, PermReply>>,
    perm_seq: AtomicU64,
    open_tools: Mutex<HashSet<String>>,
    tool_titles: Mutex<HashMap<String, String>>,
    /// Pending file edits extracted from Edit/Write `tool_use`, emitted when `tool_result` succeeds.
    pending_edits: Mutex<HashMap<String, (PathBuf, u32, u32)>>,
    got_text_delta: AtomicBool,
    session: Mutex<Option<SessionId>>,
    active_model: Mutex<Option<String>>,
    turn_done: Mutex<Option<oneshot::Sender<(String, Option<String>)>>>,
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
    }
}

pub struct ClaudeDriver {
    def: HarnessDef,
    opts: AgentOptions,
    stdin: Arc<tokio::sync::Mutex<ChildStdin>>,
    req_seq: AtomicU64,
    ctrl_pending: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>>,
    shared: Arc<Shared>,
    exited: watch::Receiver<bool>,
    pid: i32,
    discovered_models: Mutex<Vec<String>>,
}

impl ClaudeDriver {
    pub async fn spawn_with(
        def: &HarnessDef,
        cwd: &Path,
        mcp: Vec<McpServerSpec>,
        opts: AgentOptions,
        resume: Option<SessionId>,
    ) -> Result<ClaudeDriver> {
        let (prog, base_args) =
            def.command.split_first().ok_or_else(|| anyhow!("harness {} has an empty command", def.id))?;
        let mut args: Vec<String> = base_args.to_vec();
        args.extend([
            "--print".into(),
            "--input-format".into(),
            "stream-json".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--verbose".into(),
            "--include-partial-messages".into(),
            "--permission-prompt-tool".into(),
            "stdio".into(),
        ]);

        if let Some(m) = &def.model {
            args.extend(["--model".into(), m.clone()]);
        }
        if let Some(e) = def.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !args.iter().any(|a| a == "--effort") {
                args.extend(["--effort".into(), e.to_string()]);
            }
        }
        if let Some(sid) = &resume {
            args.extend(["--resume".into(), sid.clone()]);
        }
        let (mcp, remote_mcp_sock) = prepare_mcp(def, mcp);
        if !mcp.is_empty() {
            let mut servers = serde_json::Map::new();
            for m in &mcp {
                if let Some((cmd, cmd_args)) = m.command.split_first() {
                    let mut entry = json!({ "command": cmd, "args": cmd_args });
                    if !m.env.is_empty() {
                        let env_map: serde_json::Map<String, Value> =
                            m.env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
                        entry["env"] = Value::Object(env_map);
                    }
                    servers.insert(m.name.clone(), entry);
                }
            }
            args.extend(["--mcp-config".into(), json!({ "mcpServers": servers }).to_string()]);
            if opts.permissions.is_lead() {
                args.push("--strict-mcp-config".into());
            }
        }

        if opts.permissions == Permissions::Coordinator {
            // Coordinators only route and summarize — strip unused coding tools/plugins/skills
            // without touching reasoning effort or context compaction.
            args.extend([
                "--permission-mode".into(),
                "default".into(),
                "--disable-slash-commands".into(),
                "--settings".into(),
                r#"{"enabledPlugins":{}}"#.into(),
                "--tools".into(),
                "Read,Glob,Grep".into(),
                "--disallowedTools".into(),
                "Bash,Edit,Write,NotebookEdit,Agent".into(),
            ]);
        } else if opts.permissions == Permissions::Lead {
            // Active Lead: reads, safe checks, and small edits — every call is decided by
            // `permissions::decide` through `can_use_tool` (default mode asks for each one).
            args.extend([
                "--permission-mode".into(),
                "default".into(),
                "--disable-slash-commands".into(),
                "--settings".into(),
                r#"{"enabledPlugins":{}}"#.into(),
                "--tools".into(),
                "Read,Glob,Grep,Bash,Edit,MultiEdit,Write,WebFetch,WebSearch".into(),
                "--disallowedTools".into(),
                "Agent,NotebookEdit".into(),
            ]);
        } else if opts.permissions == Permissions::Deny {
            args.extend([
                "--permission-mode".into(),
                "default".into(),
                "--disallowedTools".into(),
                "Bash,Edit,Write,NotebookEdit,Agent".into(),
            ]);
        } else if opts.read_only || opts.permissions == Permissions::ReadOnly {
            args.extend([
                "--permission-mode".into(),
                "default".into(),
                "--disallowedTools".into(),
                "Edit,Write,NotebookEdit,Agent".into(),
            ]);
        } else if opts.permissions == Permissions::Allow {
            args.extend([
                "--permission-mode".into(),
                "bypassPermissions".into(),
                "--disallowedTools".into(),
                "Agent".into(),
            ]);
        } else {
            args.extend(["--permission-mode".into(), "default".into(), "--disallowedTools".into(), "Agent".into()]);
        }

        let mut extra_env = std::collections::BTreeMap::new();
        if !def.env.contains_key("CLAUDE_AUTOCOMPACT_PCT_OVERRIDE")
            && std::env::var_os("CLAUDE_AUTOCOMPACT_PCT_OVERRIDE").is_none()
        {
            extra_env.insert("CLAUDE_AUTOCOMPACT_PCT_OVERRIDE".into(), "65".into());
        }
        let mut cmd =
            build_spawn_command(def, cwd, prog, &args, &extra_env, &["ANTHROPIC_API_KEY"], remote_mcp_sock.as_deref());
        let mut child = cmd.spawn().with_context(|| format!("spawning {} ({})", def.id, def.command.join(" ")))?;
        let pid = child.id().ok_or_else(|| anyhow!("claude exited immediately"))? as i32;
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
            pending_perms: Mutex::new(HashMap::new()),
            perm_seq: AtomicU64::new(0),
            open_tools: Mutex::new(HashSet::new()),
            tool_titles: Mutex::new(HashMap::new()),
            pending_edits: Mutex::new(HashMap::new()),
            got_text_delta: AtomicBool::new(false),
            session: Mutex::new(resume),
            active_model: Mutex::new(def.model.clone()),
            turn_done: Mutex::new(None),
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

        let ctrl_pending: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>> = Arc::new(Mutex::new(HashMap::new()));
        let cp_read = ctrl_pending.clone();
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
                if let Some(sid) = v["session_id"].as_str().filter(|s| !s.is_empty()) {
                    *sh_read.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(sid.to_string());
                }
                let live_model = if v["type"].as_str() == Some("system") && v["subtype"].as_str() == Some("init") {
                    v["model"].as_str()
                } else if v["type"].as_str() == Some("assistant") {
                    v["message"]["model"].as_str()
                } else {
                    None
                };
                if let Some(m) = live_model.map(str::trim).filter(|m| !m.is_empty() && !m.starts_with('<')) {
                    let mut cur = sh_read.active_model.lock().unwrap_or_else(|e| e.into_inner());
                    if cur.as_deref() != Some(m) {
                        *cur = Some(m.to_string());
                        drop(cur);
                        sh_read.emit(AgentEvent::ModelResolved(m.to_string()));
                    }
                }
                match v["type"].as_str() {
                    Some("control_response") => {
                        let rid = v["response"]["request_id"].as_str().unwrap_or_default().to_string();
                        if let Some(tx) = cp_read.lock().unwrap_or_else(|e| e.into_inner()).remove(&rid) {
                            let _ = tx.send(v["response"].clone());
                        }
                    }
                    Some("control_request") => {
                        let rid = v["request_id"].as_str().unwrap_or_default().to_string();
                        let req = v["request"].clone();
                        handle_control_request(&sh_read, &stdin_read, rid, &req);
                    }
                    _ => handle_stream_message(&sh_read, &v),
                }
            }
        });

        let d = ClaudeDriver {
            def: def.clone(),
            opts,
            stdin,
            req_seq: AtomicU64::new(1),
            ctrl_pending,
            shared,
            exited,
            pid,
            discovered_models: Mutex::new(Vec::new()),
        };

        let init = d
            .control_request(json!({ "subtype": "initialize" }), d.opts.startup_timeout)
            .await
            .map_err(|e| d.fatal(e))?;
        if init["subtype"].as_str() == Some("error") {
            let msg = init["error"].as_str().unwrap_or("claude initialize failed").to_string();
            return Err(d.fatal(anyhow!(msg)));
        }
        let mut found = Vec::new();
        for m in init["response"]["models"].as_array().into_iter().flatten() {
            if let Some(id) = m["value"].as_str().filter(|s| !s.is_empty() && *s != "default") {
                if !found.iter().any(|x| x == id) {
                    found.push(id.to_string());
                }
            }
        }
        if !found.is_empty() {
            *d.discovered_models.lock().unwrap_or_else(|e| e.into_inner()) = found;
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
        self.shared.session.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn harness(&self) -> &HarnessDef {
        &self.def
    }

    pub fn discovered_models(&self) -> Vec<String> {
        self.discovered_models.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn active_model(&self) -> Option<String> {
        self.shared.active_model.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn pid(&self) -> i32 {
        self.pid
    }

    pub fn has_exited(&self) -> bool {
        *self.exited.borrow() || self.shared.shutting_down.load(Ordering::Relaxed)
    }

    pub async fn new_session(&self) -> Result<SessionId> {
        Ok(self.session_id().unwrap_or_default())
    }

    pub async fn load_session(&self, id: SessionId) -> Result<()> {
        *self.shared.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(id);
        Ok(())
    }

    pub async fn prompt(&self, text: String) -> Result<()> {
        self.shared.open_tools.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.shared.tool_titles.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.shared.pending_edits.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.shared.got_text_delta.store(false, Ordering::SeqCst);

        let (done_tx, mut done_rx) = oneshot::channel();
        *self.shared.turn_done.lock().unwrap_or_else(|e| e.into_inner()) = Some(done_tx);
        self.shared.in_turn.store(true, Ordering::SeqCst);
        let _guard = TurnGuard(&self.shared);
        self.shared.touch();

        if let Err(e) =
            write_ndjson(&self.stdin, &json!({ "type": "user", "message": { "role": "user", "content": text } })).await
        {
            let msg = format!("writing prompt to claude: {e:#}");
            self.shared.emit(AgentEvent::Error(msg.clone()));
            self.shared.emit(AgentEvent::TurnEnded { stop_reason: super::TransportStop::Failed });
            return Err(anyhow!(msg));
        }

        let mut exited = self.exited.clone();
        let idle = self.opts.turn_idle_timeout;
        loop {
            let wait = idle.saturating_sub(self.shared.idle_for());
            tokio::select! {
                res = &mut done_rx => {
                    return match res {
                        Ok((stop_reason, None)) => {
                            self.shared.emit(AgentEvent::TurnEnded { stop_reason: super::TransportStop::from_provider(stop_reason) });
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
        write_ndjson(&self.stdin, &json!({ "type": "user", "message": { "role": "user", "content": text } }))
            .await
            .context("steering active claude turn")?;
        self.shared.touch();
        Ok(())
    }

    pub fn cancel(&self) {
        let rid = format!("req-{}", self.req_seq.fetch_add(1, Ordering::Relaxed));
        let stdin = self.stdin.clone();
        tokio::spawn(async move {
            let _ = write_ndjson(
                &stdin,
                &json!({
                    "type": "control_request",
                    "request_id": rid,
                    "request": { "subtype": "interrupt" },
                }),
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

    async fn control_request(&self, req: Value, timeout: Duration) -> Result<Value> {
        let rid = format!("req-{}", self.req_seq.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        self.ctrl_pending.lock().unwrap_or_else(|e| e.into_inner()).insert(rid.clone(), tx);
        write_ndjson(&self.stdin, &json!({ "type": "control_request", "request_id": rid, "request": req })).await?;
        let mut exited = self.exited.clone();
        tokio::select! {
            r = tokio::time::timeout(timeout, rx) => match r {
                Ok(Ok(v)) => Ok(v),
                Ok(Err(_)) => Err(anyhow!("claude closed during control_request{}", tail_suffix(&self.shared.stderr_text()))),
                Err(_) => {
                    self.ctrl_pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&rid);
                    Err(anyhow!("claude initialize timed out after {}s", timeout.as_secs()))
                }
            },
            _ = wait_exit(&mut exited) => {
                self.ctrl_pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&rid);
                Err(anyhow!("agent exited during initialize{}", tail_suffix(&self.shared.stderr_text())))
            }
        }
    }

    fn fatal(&self, e: anyhow::Error) -> anyhow::Error {
        fatal_teardown(self.pid, &self.shared.shutting_down, &self.shared.exit_emitted, &self.shared.events, e)
    }
}

impl Drop for ClaudeDriver {
    fn drop(&mut self) {
        drop_process_group(self.pid, &self.shared.shutting_down, &self.exited);
    }
}

/// Read-only built-in Claude tools safe for coordinators.
fn is_claude_readonly_tool(tool_name: &str) -> bool {
    matches!(tool_name, "Read" | "Glob" | "Grep" | "LS" | "WebFetch" | "WebSearch" | "ToolSearch" | "LSP")
}

fn claude_tool_title(tool_name: &str, input: &Value) -> String {
    match tool_name {
        "Bash" => input["command"]
            .as_str()
            .map(|c| {
                let s = c.trim();
                if s.len() > 72 {
                    format!("{}…", &s[..72])
                } else {
                    s.to_string()
                }
            })
            .unwrap_or_else(|| "Bash".into()),
        "Edit" | "Write" | "Read" => match input["file_path"].as_str() {
            Some(p) => format!("{tool_name} {p}"),
            None => tool_name.to_string(),
        },
        _ => tool_name.to_string(),
    }
}

fn handle_control_request(
    sh: &Arc<Shared>,
    stdin: &Arc<tokio::sync::Mutex<ChildStdin>>,
    request_id: String,
    req: &Value,
) {
    sh.touch();
    let sub = req["subtype"].as_str().unwrap_or("");
    if sub != "can_use_tool" {
        let stdin2 = stdin.clone();
        tokio::spawn(async move {
            let _ = write_ndjson(
                &stdin2,
                &json!({
                    "type": "control_response",
                    "response": { "subtype": "success", "request_id": request_id, "response": {} }
                }),
            )
            .await;
        });
        return;
    }

    let tool_name = req["tool_name"].as_str().unwrap_or("");
    let input = req["input"].clone();
    let tool_use_id = req["tool_use_id"].as_str().unwrap_or("").to_string();
    let title = claude_tool_title(tool_name, &input);
    let preq = claude_perm_request(tool_name, &input, &title);
    let decision = decide(sh.permissions, &preq, sh.owner.as_ref());
    let deny_reason = decision
        .as_ref()
        .filter(|d| !d.allow)
        .map(|d| d.reason.clone())
        .unwrap_or_else(|| "Denied by the user in swarm.".to_string());

    let stdin2 = stdin.clone();
    let reply = move |allow: bool| {
        let body = if allow {
            json!({ "behavior": "allow", "updatedInput": input, "toolUseID": tool_use_id })
        } else {
            json!({ "behavior": "deny", "message": deny_reason, "toolUseID": tool_use_id })
        };
        tokio::spawn(async move {
            let _ = write_ndjson(
                &stdin2,
                &json!({
                    "type": "control_response",
                    "response": { "subtype": "success", "request_id": request_id, "response": body }
                }),
            )
            .await;
        });
    };

    match decision {
        None => {
            let id = format!("perm-{}", sh.perm_seq.fetch_add(1, Ordering::Relaxed) + 1);
            sh.pending_perms.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), Box::new(reply));
            sh.emit(AgentEvent::Permission { id, title });
        }
        Some(d) => {
            if sh.permissions != Permissions::Allow {
                eprintln!(
                    "swarm: claude {:?} can_use_tool {tool_name} ({title}) → {}",
                    sh.permissions,
                    if d.allow { "allow" } else { "reject" }
                );
            }
            if !d.allow {
                sh.emit(AgentEvent::PolicyDenied { title: title.clone(), reason: d.reason });
            }
            reply(d.allow);
        }
    }
}

/// Normalize a Claude `can_use_tool` request into the shared `PermRequest` shape.
fn claude_perm_request(tool_name: &str, input: &Value, title: &str) -> PermRequest {
    let path = |k: &str| input[k].as_str().map(PathBuf::from);
    let (kind, command, paths) = match tool_name {
        "Bash" => (Some("execute"), input["command"].as_str().map(str::to_string), vec![]),
        "Edit" | "MultiEdit" | "Write" => (Some("edit"), None, path("file_path").into_iter().collect()),
        "NotebookEdit" => (Some("edit"), None, path("notebook_path").into_iter().collect()),
        t if is_claude_readonly_tool(t) => {
            (Some(if matches!(t, "WebFetch" | "WebSearch") { "fetch" } else { "read" }), None, vec![])
        }
        t if is_swarm_tool_name(t) => (Some("other"), None, vec![]),
        _ => (Some("other"), None, vec![]),
    };
    let title = if is_swarm_tool_name(tool_name) { tool_name.to_string() } else { title.to_string() };
    PermRequest { kind: kind.map(str::to_string), title, command, paths }
}

fn handle_stream_message(sh: &Shared, v: &Value) {
    sh.touch();
    if !sh.in_turn.load(Ordering::SeqCst) {
        return;
    }
    match v["type"].as_str() {
        Some("stream_event") => {
            let ev = &v["event"];
            if ev["type"].as_str() == Some("content_block_start")
                && ev["content_block"]["type"].as_str() == Some("text")
                && sh.got_text_delta.load(Ordering::SeqCst)
            {
                // a new text block after earlier text in this turn starts a new paragraph,
                // so sentences from separate blocks never run together
                sh.emit(AgentEvent::Text("\n\n".into()));
            }
            if ev["type"].as_str() == Some("content_block_delta") {
                match ev["delta"]["type"].as_str() {
                    Some("text_delta") => {
                        if let Some(t) = ev["delta"]["text"].as_str().filter(|t| !t.is_empty()) {
                            sh.got_text_delta.store(true, Ordering::SeqCst);
                            sh.emit(AgentEvent::Text(t.to_string()));
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(t) = ev["delta"]["thinking"].as_str().filter(|t| !t.is_empty()) {
                            sh.emit(AgentEvent::Thought(t.to_string()));
                        }
                    }
                    _ => {}
                }
            }
        }
        Some("system") if v["subtype"].as_str() == Some("api_retry") => {
            // Claude Code retries overloaded / 5xx API errors itself; surface each attempt
            let attempt = v["attempt"].as_u64().unwrap_or(1) as u32;
            let status = v["error_status"].as_u64().map(|s| format!("HTTP {s}: ")).unwrap_or_default();
            let err = v["error"].as_str().unwrap_or("API error");
            sh.emit(AgentEvent::Retrying { attempt, message: format!("{status}{err}") });
        }
        Some("assistant") => {
            // Per-request usage: everything sent as input this request is the live context.
            if let Some(u) = v["message"]["usage"].as_object() {
                let used: u64 = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"]
                    .iter()
                    .filter_map(|k| u.get(*k).and_then(Value::as_u64))
                    .sum();
                if used > 0 {
                    sh.emit(AgentEvent::Context { used, window: None });
                }
            }
            for block in v["message"]["content"].as_array().into_iter().flatten() {
                if block["type"].as_str() == Some("tool_use") {
                    let id = block["id"].as_str().unwrap_or("").to_string();
                    let name = block["name"].as_str().unwrap_or("tool");
                    let input = &block["input"];
                    let title = claude_tool_title(name, input);
                    if !id.is_empty() {
                        sh.open_tools.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone());
                        sh.tool_titles.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), title.clone());
                        if let Some(edit) = extract_file_edit(name, input) {
                            sh.pending_edits.lock().unwrap_or_else(|e| e.into_inner()).insert(id, edit);
                        }
                    }
                    sh.emit(AgentEvent::ToolCall { title, status: "in_progress".into() });
                }
            }
        }
        Some("user") => {
            for block in v["message"]["content"].as_array().into_iter().flatten() {
                if block["type"].as_str() == Some("tool_result") {
                    let id = block["tool_use_id"].as_str().unwrap_or("");
                    if !id.is_empty() {
                        sh.open_tools.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
                    }
                    let title = sh.tool_titles.lock().unwrap_or_else(|e| e.into_inner()).remove(id).unwrap_or_default();
                    let is_err = block["is_error"].as_bool().unwrap_or(false);
                    sh.emit(AgentEvent::ToolCall { title, status: if is_err { "failed" } else { "completed" }.into() });
                    if let Some((path, added, removed)) =
                        sh.pending_edits.lock().unwrap_or_else(|e| e.into_inner()).remove(id)
                    {
                        if !is_err {
                            sh.emit(AgentEvent::FileEdit { path, added, removed });
                        }
                    }
                }
            }
        }
        Some("result") => {
            if let Some(u) = v.get("usage").and_then(Value::as_object) {
                let inp = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                let cw = u.get("cache_creation_input_tokens").and_then(Value::as_u64).unwrap_or(0);
                let cr = u.get("cache_read_input_tokens").and_then(Value::as_u64).unwrap_or(0);
                let out = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                let total = inp + cw + cr + out;
                let cost = v.get("total_cost_usd").and_then(Value::as_f64).unwrap_or(0.0);
                if total > 0 || cost > 0.0 {
                    sh.emit(AgentEvent::Usage {
                        total_tokens: total,
                        cached_tokens: cr,
                        output_tokens: out,
                        cost_usd: cost,
                        cumulative: false,
                    });
                }
            }
            let subtype = v["subtype"].as_str().unwrap_or("end_turn").to_string();
            let is_err = v["is_error"].as_bool().unwrap_or(false) || subtype.starts_with("error");
            let result_text = v["result"].as_str().unwrap_or("").trim();
            if is_err {
                let msg = if !result_text.is_empty() {
                    result_text.to_string()
                } else {
                    format!("claude turn failed ({subtype})")
                };
                if let Some(tx) = sh.turn_done.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = tx.send((subtype, Some(msg)));
                }
            } else {
                if !sh.got_text_delta.load(Ordering::SeqCst) && !result_text.is_empty() {
                    sh.emit(AgentEvent::Text(result_text.to_string()));
                }
                let reason = if subtype == "success" { "end_turn".to_string() } else { subtype };
                if let Some(tx) = sh.turn_done.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = tx.send((reason, None));
                }
            }
        }
        _ => {}
    }
}

fn extract_file_edit(tool_name: &str, input: &Value) -> Option<(PathBuf, u32, u32)> {
    let path = input["file_path"].as_str()?;
    match tool_name {
        "Edit" => {
            let old = input["old_string"].as_str().unwrap_or("");
            let new = input["new_string"].as_str().unwrap_or("");
            let (added, removed) = line_delta(old, new);
            Some((PathBuf::from(path), added, removed))
        }
        "Write" => {
            let content = input["content"].as_str().unwrap_or("");
            let (added, removed) = line_delta("", content);
            Some((PathBuf::from(path), added, removed))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::config::{HarnessDef, Protocol};

    /// Deterministic fake `claude stream-json` contract test: verifies initialize model
    /// discovery, structured `can_use_tool` coordinator policy, `session_id` capture,
    /// `FileEdit` emission, and `is_error=true` with `subtype="success"` error handling.
    #[tokio::test(flavor = "multi_thread")]
    async fn claude_native_contract_coordinator_and_errors() {
        let script = r#"
import json, sys
for line in sys.stdin:
    m = json.loads(line)
    t = m.get("type")
    if t == "control_request" and (m.get("request") or {}).get("subtype") == "initialize":
        print(json.dumps({"type": "control_response", "response": {
            "subtype": "success", "request_id": m["request_id"],
            "response": {"models": [{"value": "default"}, {"value": "haiku"}, {"value": "sonnet"}]}
        }}), flush=True)
    elif t == "user":
        content = (m.get("message") or {}).get("content", "")
        print(json.dumps({"type": "system", "subtype": "init", "session_id": "cl-sess-99", "model": "claude-haiku-5-5"}), flush=True)
        if content == "quota":
            print(json.dumps({"type": "result", "subtype": "success", "is_error": True, "session_id": "cl-sess-99", "result": "You've hit your 5-hour limit"}), flush=True)
            continue
        # 1. Ask to use swarm MCP tool -> must allow
        print(json.dumps({"type": "control_request", "request_id": "c1", "request": {
            "subtype": "can_use_tool", "tool_name": "mcp__swarm__start_thread", "input": {}, "tool_use_id": "u1"
        }}), flush=True)
        r1 = json.loads(sys.stdin.readline())
        ok_mcp = ((r1.get("response") or {}).get("response") or {}).get("behavior") == "allow"
        # 2. Ask to use Write -> must deny
        print(json.dumps({"type": "control_request", "request_id": "c2", "request": {
            "subtype": "can_use_tool", "tool_name": "Write", "input": {"file_path": "x.txt", "content": "hi"}, "tool_use_id": "u2"
        }}), flush=True)
        r2 = json.loads(sys.stdin.readline())
        ok_deny = ((r2.get("response") or {}).get("response") or {}).get("behavior") == "deny"
        print(json.dumps({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": f"mcp={ok_mcp} deny={ok_deny}"}}}), flush=True)
        print(json.dumps({"type": "result", "subtype": "success", "is_error": False, "session_id": "cl-sess-99", "total_cost_usd": 0.12, "usage": {"input_tokens": 100, "cache_creation_input_tokens": 400, "cache_read_input_tokens": 2000, "output_tokens": 50}}), flush=True)
"#;
        let def = HarnessDef {
            id: "fake-claude-native".into(),
            name: "Fake Claude".into(),
            protocol: Some(Protocol::Claude),
            command: vec!["python3".into(), "-u".into(), "-c".into(), script.into()],
            model: Some("haiku".into()),
            effort: None,
            models: vec![],
            color: "#d97757".into(),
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
        assert_eq!(h.discovered_models(), vec!["haiku", "sonnet"]);
        let mut rx = h.events();
        h.prompt("go".into()).await.unwrap();
        assert_eq!(h.session_id().as_deref(), Some("cl-sess-99"));
        let mut text = String::new();
        let mut usage = None;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AgentEvent::Text(t) => text.push_str(&t),
                AgentEvent::Usage { total_tokens, output_tokens, cost_usd, cumulative, .. } => {
                    usage = Some((total_tokens, output_tokens, cost_usd, cumulative));
                }
                _ => {}
            }
        }
        assert_eq!(text, "mcp=True deny=True");
        assert_eq!(usage, Some((2550, 50, 0.12, false)));
        assert_eq!(h.active_model().as_deref(), Some("claude-haiku-5-5"));
        // Quota error with subtype="success" and is_error=true must return Err!
        let err = h.prompt("quota".into()).await.unwrap_err().to_string();
        assert!(err.contains("5-hour limit"), "unexpected error: {err}");
        h.shutdown().await;
    }
}
