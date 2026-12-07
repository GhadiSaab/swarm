//! Native OpenCode driver: drives `opencode run --standalone --format json` over stdio NDJSON
//! (Paperclip-style), with zero ACP wrapper and zero HTTP/SSE server overhead.
//!
//! Capabilities:
//! - Persistent multi-turn sessions via `--session <id>`
//! - Native MCP server injection & read-only/coordinator permission rules via `OPENCODE_CONFIG_CONTENT`
//! - Live model discovery via `opencode models`
//! - Model + reasoning variant selection via `--model provider/model#variant`
//! - Works identically locally and over SSH remotes via `build_spawn_command`

use super::{
    build_spawn_command, drop_process_group, idle_since, is_auth_text, line_delta, prepare_mcp, touch_activity,
    AgentEvent, AgentOptions, McpServerSpec, Permissions, SessionId, TransportStop,
};
use crate::config::HarnessDef;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{broadcast, watch};

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

fn lock_or_recover<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct OpenCodeDriver {
    def: HarnessDef,
    cwd: PathBuf,
    mcp: Vec<McpServerSpec>,
    opts: AgentOptions,
    events: broadcast::Sender<AgentEvent>,
    session: Mutex<Option<SessionId>>,
    active_model: Mutex<Option<String>>,
    discovered_models: Mutex<Vec<String>>,
    active_pid: Arc<AtomicI32>,
    active_turn_exited: Mutex<Option<watch::Receiver<bool>>>,
    cancelled: Arc<AtomicBool>,
    shutting_down: AtomicBool,
    exited: AtomicBool,
}

impl OpenCodeDriver {
    pub async fn spawn_with(
        def: &HarnessDef,
        cwd: &Path,
        mcp: Vec<McpServerSpec>,
        opts: AgentOptions,
        resume: Option<SessionId>,
    ) -> Result<OpenCodeDriver> {
        if def.command.is_empty() {
            bail!("harness {} has an empty command", def.id);
        }
        let discovered = discover_models(def, cwd, opts.startup_timeout).await;
        let (events, _) = broadcast::channel(512);
        let active_model = def.model.clone();
        Ok(OpenCodeDriver {
            def: def.clone(),
            cwd: cwd.to_path_buf(),
            mcp,
            opts,
            events,
            session: Mutex::new(resume),
            active_model: Mutex::new(active_model),
            discovered_models: Mutex::new(discovered),
            active_pid: Arc::new(AtomicI32::new(0)),
            active_turn_exited: Mutex::new(None),
            cancelled: Arc::new(AtomicBool::new(false)),
            shutting_down: AtomicBool::new(false),
            exited: AtomicBool::new(false),
        })
    }

    pub fn events(&self) -> broadcast::Receiver<AgentEvent> {
        self.events.subscribe()
    }

    pub fn supports_load(&self) -> bool {
        true
    }

    pub fn session_id(&self) -> Option<SessionId> {
        lock_or_recover(&self.session).clone()
    }

    pub fn harness(&self) -> &HarnessDef {
        &self.def
    }

    pub fn discovered_models(&self) -> Vec<String> {
        lock_or_recover(&self.discovered_models).clone()
    }

    pub fn active_model(&self) -> Option<String> {
        lock_or_recover(&self.active_model).clone()
    }

    pub fn pid(&self) -> i32 {
        self.active_pid.load(Ordering::Relaxed)
    }

    pub fn has_exited(&self) -> bool {
        self.exited.load(Ordering::Relaxed)
    }

    pub fn supports_steer(&self) -> bool {
        false
    }

    fn kill_active_turn(&self) {
        let pid = self.active_pid.load(Ordering::SeqCst);
        if pid > 0 {
            if let Some(exited_rx) = lock_or_recover(&self.active_turn_exited).clone() {
                let dummy_shutdown = AtomicBool::new(false);
                drop_process_group(pid, &dummy_shutdown, &exited_rx);
            }
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.kill_active_turn();
    }

    pub fn respond_permission(&self, _id: &str, _allow: bool) -> Result<()> {
        Ok(())
    }

    pub async fn new_session(&self) -> Result<SessionId> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        let sid = format!("ses_swarmy_{nanos:x}_{}_{seq}", std::process::id());
        *lock_or_recover(&self.session) = Some(sid.clone());
        Ok(sid)
    }

    pub async fn load_session(&self, id: SessionId) -> Result<()> {
        *lock_or_recover(&self.session) = Some(id);
        Ok(())
    }

    pub async fn steer(&self, _text: &str) -> Result<()> {
        bail!("opencode run does not support mid-turn steer")
    }

    pub async fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        self.exited.store(true, Ordering::SeqCst);
        self.kill_active_turn();
        self.active_pid.store(0, Ordering::SeqCst);
        let _ = self.events.send(AgentEvent::Exited { error: None });
    }

    fn is_read_only(&self) -> bool {
        self.opts.read_only || matches!(self.opts.permissions, Permissions::Coordinator)
    }

    fn build_config_content(&self, mcp_specs: &[McpServerSpec]) -> String {
        let mut mcp_map = Map::new();
        for spec in mcp_specs {
            let mut env_map = Map::new();
            for (k, v) in &spec.env {
                env_map.insert(k.clone(), Value::String(v.clone()));
            }
            let mut entry = Map::new();
            entry.insert("type".into(), Value::String("local".into()));
            entry.insert("command".into(), Value::Array(spec.command.iter().cloned().map(Value::String).collect()));
            if !env_map.is_empty() {
                entry.insert("environment".into(), Value::Object(env_map));
            }
            mcp_map.insert(spec.name.clone(), Value::Object(entry));
        }

        let mut perm_map = Map::new();
        if self.is_read_only() {
            perm_map.insert("*".into(), Value::String("deny".into()));
            for tool in ["read", "glob", "grep", "list", "webfetch", "websearch", "todoread", "question"] {
                perm_map.insert(tool.into(), Value::String("allow".into()));
            }
            perm_map.insert("swarm_*".into(), Value::String("allow".into()));
            for spec in mcp_specs {
                perm_map.insert(format!("{}_*", spec.name), Value::String("allow".into()));
            }
        } else {
            perm_map.insert("*".into(), Value::String("allow".into()));
        }

        json!({
            "mcp": mcp_map,
            "permission": perm_map,
        })
        .to_string()
    }

    fn build_model_arg(&self) -> Option<String> {
        let model = self.def.model.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
        let effort = self.def.effort.as_deref().map(str::trim).filter(|s| !s.is_empty());
        match effort {
            Some(e) if !model.contains('#') => Some(format!("{model}#{e}")),
            _ => Some(model.to_string()),
        }
    }

    fn build_run_args(&self) -> Result<(String, Vec<String>)> {
        let (prog, base_args) =
            self.def.command.split_first().ok_or_else(|| anyhow!("harness {} has an empty command", self.def.id))?;
        let mut args: Vec<String> = base_args.to_vec();
        if !args.iter().any(|a| a == "run") {
            args.push("run".into());
        }
        args.extend([
            "--standalone".into(),
            "--format".into(),
            "json".into(),
            "--thinking".into(),
            "--archived".into(),
        ]);
        if !self.is_read_only() {
            args.push("--auto".into());
        }
        if let Some(sid) = self.session_id() {
            args.extend(["--session".into(), sid]);
        }
        if let Some(m) = self.build_model_arg() {
            args.extend(["--model".into(), m]);
        }
        Ok((prog.clone(), args))
    }

    pub async fn prompt(&self, text: String) -> Result<()> {
        if self.shutting_down.load(Ordering::SeqCst) {
            bail!("opencode driver is shutting down");
        }
        self.cancelled.store(false, Ordering::SeqCst);

        let (prog, args) = self.build_run_args()?;
        let (mcp_specs, remote_mcp_sock) = prepare_mcp(&self.def, self.mcp.clone());
        let mut extra_env = BTreeMap::new();
        extra_env.insert("OPENCODE_CONFIG_CONTENT".into(), self.build_config_content(&mcp_specs));

        let mut cmd =
            build_spawn_command(&self.def, &self.cwd, &prog, &args, &extra_env, &[], remote_mcp_sock.as_deref());
        let mut child = cmd.spawn().with_context(|| format!("spawning opencode (`{}`)", self.def.command.join(" ")))?;

        let pid = child.id().and_then(|p| i32::try_from(p).ok()).unwrap_or(0);
        let (turn_exited_tx, turn_exited_rx) = watch::channel(false);
        *lock_or_recover(&self.active_turn_exited) = Some(turn_exited_rx);
        self.active_pid.store(pid, Ordering::SeqCst);

        let mut stdin = child.stdin.take().ok_or_else(|| anyhow!("opencode child missing stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow!("opencode child missing stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| anyhow!("opencode child missing stderr"))?;

        let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let stderr_tail_bg = Arc::clone(&stderr_tail);
        let stderr_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut q = lock_or_recover(&stderr_tail_bg);
                q.push_back(line);
                if q.len() > 40 {
                    q.pop_front();
                }
            }
        });

        let write_res = async {
            stdin.write_all(text.as_bytes()).await?;
            if !text.ends_with('\n') {
                stdin.write_all(b"\n").await?;
            }
            stdin.shutdown().await?;
            Ok::<(), std::io::Error>(())
        }
        .await;
        drop(stdin);
        if let Err(e) = write_res {
            self.kill_active_turn();
            let _ = child.wait().await;
            let _ = turn_exited_tx.send(true);
            self.active_pid.store(0, Ordering::SeqCst);
            *lock_or_recover(&self.active_turn_exited) = None;
            return Err(e).context("writing prompt to opencode stdin");
        }

        let started = Instant::now();
        let last_activity = AtomicU64::new(0);
        touch_activity(started, &last_activity);

        let mut lines = BufReader::new(stdout).lines();
        let mut turn_error: Option<String> = None;
        let mut last_reason: Option<String> = None;
        let mut timed_out = false;
        let idle_limit = self.opts.turn_idle_timeout;

        loop {
            let remaining = idle_limit.saturating_sub(idle_since(started, &last_activity));
            if remaining.is_zero() {
                timed_out = true;
                self.kill_active_turn();
                break;
            }
            match tokio::time::timeout(remaining, lines.next_line()).await {
                Ok(Ok(Some(line))) => {
                    touch_activity(started, &last_activity);
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                        self.handle_event(&val, &mut turn_error, &mut last_reason);
                    }
                }
                Ok(Ok(None)) => break,
                Ok(Err(e)) => {
                    turn_error.get_or_insert_with(|| format!("reading opencode stdout: {e}"));
                    break;
                }
                Err(_) => {
                    timed_out = true;
                    self.kill_active_turn();
                    break;
                }
            }
        }

        let status = child.wait().await.ok();
        let _ = turn_exited_tx.send(true);
        self.active_pid.store(0, Ordering::SeqCst);
        *lock_or_recover(&self.active_turn_exited) = None;
        let _ = stderr_task.await;

        let stderr_text = lock_or_recover(&stderr_tail).iter().cloned().collect::<Vec<_>>().join("\n");
        let cancelled = self.cancelled.load(Ordering::SeqCst);

        let stop_reason = if cancelled {
            TransportStop::Cancelled("cancelled".into())
        } else if timed_out {
            let msg = format!("opencode turn timed out after {}s of inactivity", idle_limit.as_secs());
            let _ = self.events.send(AgentEvent::Error(msg));
            TransportStop::TimedOut
        } else if let Some(err) = turn_error {
            let _ = self.events.send(AgentEvent::Error(err));
            TransportStop::Failed
        } else if status.is_some_and(|s| !s.success()) {
            let code = status.and_then(|s| s.code()).map(|c| c.to_string()).unwrap_or_else(|| "signal".into());
            let detail = stderr_text.trim();
            let msg = if detail.is_empty() {
                format!("opencode exited with status {code}")
            } else if is_auth_text(detail) {
                format!("opencode authentication error: {detail}")
            } else {
                format!("opencode exited with status {code}: {detail}")
            };
            let _ = self.events.send(AgentEvent::Error(msg));
            TransportStop::Failed
        } else {
            let reason = last_reason.unwrap_or_else(|| "end_turn".into());
            TransportStop::Completed(reason)
        };

        let _ = self.events.send(AgentEvent::TurnEnded { stop_reason });
        Ok(())
    }

    fn handle_event(&self, val: &Value, turn_error: &mut Option<String>, last_reason: &mut Option<String>) {
        if let Some(sid) = val.get("sessionID").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            *lock_or_recover(&self.session) = Some(sid.to_string());
        }

        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        let part = val.get("part");

        match ev_type {
            "text" => {
                if let Some(text) = part.and_then(|p| p.get("text")).and_then(Value::as_str) {
                    if !text.is_empty() {
                        let _ = self.events.send(AgentEvent::Text(text.to_string()));
                    }
                }
            }
            "reasoning" => {
                if let Some(text) = part.and_then(|p| p.get("text")).and_then(Value::as_str) {
                    if !text.is_empty() {
                        let _ = self.events.send(AgentEvent::Thought(text.to_string()));
                    }
                }
            }
            "tool_use" => {
                if let Some(p) = part {
                    let tool = p.get("tool").and_then(Value::as_str).unwrap_or("tool");
                    let state = p.get("state");
                    let status = state.and_then(|s| s.get("status")).and_then(Value::as_str).unwrap_or("completed");
                    let title = state
                        .and_then(|s| s.get("title"))
                        .and_then(Value::as_str)
                        .filter(|t| !t.is_empty())
                        .map(|t| format!("{tool}: {t}"))
                        .unwrap_or_else(|| tool.to_string());
                    let _ = self.events.send(AgentEvent::ToolCall { title, status: status.to_string() });
                    if status == "completed" {
                        if let Some(input) = state.and_then(|s| s.get("input")) {
                            if let Some((path, added, removed)) = extract_file_edit(tool, input) {
                                let _ = self.events.send(AgentEvent::FileEdit { path, added, removed });
                            }
                        }
                    }
                }
            }
            "retry" => {
                let attempt = val.get("attempt").and_then(Value::as_u64).unwrap_or(1) as u32;
                let message = val
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("retrying")
                    .to_string();
                let _ = self.events.send(AgentEvent::Retrying { attempt, message });
            }
            "error" => {
                let msg = val
                    .get("error")
                    .and_then(|e| e.get("message").or_else(|| e.get("data").and_then(|d| d.get("message"))))
                    .and_then(Value::as_str)
                    .or_else(|| val.get("message").and_then(Value::as_str))
                    .unwrap_or("opencode error")
                    .to_string();
                *turn_error = Some(msg);
            }
            "step_finish" => {
                if let Some(p) = part {
                    if let Some(r) = p.get("reason").and_then(Value::as_str) {
                        *last_reason = Some(r.to_string());
                    }
                    if let Some(model) = p.get("model").and_then(Value::as_str).filter(|m| !m.is_empty()) {
                        *lock_or_recover(&self.active_model) = Some(model.to_string());
                        let _ = self.events.send(AgentEvent::ModelResolved(model.to_string()));
                    }
                    let cost_usd = p.get("cost").and_then(Value::as_f64).unwrap_or(0.0);
                    if let Some(tok) = p.get("tokens") {
                        let input = tok.get("input").and_then(Value::as_u64).unwrap_or(0);
                        let output = tok.get("output").and_then(Value::as_u64).unwrap_or(0);
                        let reasoning = tok.get("reasoning").and_then(Value::as_u64).unwrap_or(0);
                        let cache_read =
                            tok.get("cache").and_then(|c| c.get("read")).and_then(Value::as_u64).unwrap_or(0);
                        let cache_write =
                            tok.get("cache").and_then(|c| c.get("write")).and_then(Value::as_u64).unwrap_or(0);
                        let total_tokens = input + output + reasoning + cache_read + cache_write;
                        if total_tokens > 0 || cost_usd > 0.0 {
                            let _ = self.events.send(AgentEvent::Usage {
                                total_tokens,
                                cached_tokens: cache_read,
                                output_tokens: output + reasoning,
                                cost_usd,
                                cumulative: false,
                            });
                        }
                        let ctx_used = input + cache_read + cache_write;
                        if ctx_used > 0 {
                            let _ = self.events.send(AgentEvent::Context { used: ctx_used, window: None });
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn extract_file_edit(tool: &str, input: &Value) -> Option<(PathBuf, u32, u32)> {
    let lower = tool.to_ascii_lowercase();
    if !matches!(lower.as_str(), "edit" | "write" | "multiedit" | "patch" | "apply_patch") {
        return None;
    }
    let path_str = input
        .get("filePath")
        .or_else(|| input.get("file_path"))
        .or_else(|| input.get("path"))
        .and_then(Value::as_str)?;
    let old = input.get("oldString").or_else(|| input.get("old_string")).and_then(Value::as_str).unwrap_or("");
    let new = input
        .get("newString")
        .or_else(|| input.get("new_string"))
        .or_else(|| input.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let (added, removed) = line_delta(old, new);
    Some((PathBuf::from(path_str), added, removed))
}

async fn discover_models(def: &HarnessDef, cwd: &Path, timeout: Duration) -> Vec<String> {
    let Some((prog, base_args)) = def.command.split_first() else {
        return Vec::new();
    };
    let mut args: Vec<String> = base_args.to_vec();
    args.push("models".into());
    let empty_env = BTreeMap::new();
    let mut cmd = build_spawn_command(def, cwd, prog, &args, &empty_env, &[], None);
    let limit = timeout.min(Duration::from_secs(8));
    let Ok(Ok(out)) = tokio::time::timeout(limit, cmd.output()).await else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut models = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && trimmed.contains('/') && !trimmed.contains(char::is_whitespace) {
            models.push(trimmed.to_string());
        }
    }
    models
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Protocol;
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    fn make_temp_dir(label: &str) -> PathBuf {
        let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("swarm-opencode-test-{label}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_fake_opencode(dir: &Path, script: &str) -> PathBuf {
        let path = dir.join("fake-opencode");
        std::fs::write(&path, script).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }

    fn test_def(bin: &Path) -> HarnessDef {
        HarnessDef {
            id: "opencode".into(),
            name: "OpenCode".into(),
            protocol: Some(Protocol::OpenCode),
            command: vec!["python3".into(), bin.to_string_lossy().into_owned()],
            model: Some("github-copilot/claude-sonnet-5.5".into()),
            effort: Some("high".into()),
            models: vec![],
            color: "#e5c07b".into(),
            coordinator: true,
            env: BTreeMap::new(),
            base_harness: None,
            host: None,
            remote_dir: None,
            remote_path: None,
            gated_writes: None,
        }
    }

    #[tokio::test]
    async fn opencode_contract_models_streaming_mcp_and_usage() {
        let dir = make_temp_dir("stream");
        let script = r#"#!/usr/bin/env python3
import sys, os, json

if len(sys.argv) > 1 and sys.argv[1] == "models":
    print("github-copilot/claude-sonnet-5.5")
    print("github-copilot/gpt-6-astra")
    sys.exit(0)

prompt = sys.stdin.read().strip()
cfg = json.loads(os.environ.get("OPENCODE_CONFIG_CONTENT", "{}"))
assert "swarm" in cfg.get("mcp", {}), f"missing swarm mcp: {cfg}"
assert cfg.get("permission", {}).get("*") == "deny", f"expected read-only deny: {cfg}"
assert cfg.get("permission", {}).get("swarm_*") == "allow", f"expected swarm_* allow: {cfg}"
assert "--model" in sys.argv and "github-copilot/claude-sonnet-5.5#high" in sys.argv, f"bad args: {sys.argv}"
assert "--auto" not in sys.argv, f"read-only must not pass --auto: {sys.argv}"

sid = "ses_fake_123"
if "--session" in sys.argv:
    sid = sys.argv[sys.argv.index("--session") + 1]

events = [
    {"type": "step_start", "sessionID": sid, "part": {"type": "step-start"}},
    {"type": "reasoning", "sessionID": sid, "part": {"type": "reasoning", "text": "checking repo"}},
    {"type": "tool_use", "sessionID": sid, "part": {"type": "tool", "tool": "edit", "state": {"status": "completed", "title": "src/lib.rs", "input": {"filePath": "src/lib.rs", "oldString": "a\n", "newString": "a\nb\n"}}}},
    {"type": "text", "sessionID": sid, "part": {"type": "text", "text": f"Echo: {prompt}"}},
    {"type": "step_finish", "sessionID": sid, "part": {"type": "step-finish", "reason": "stop", "cost": 0.0025, "tokens": {"input": 100, "output": 20, "reasoning": 5, "cache": {"read": 500, "write": 10}}}},
]
for ev in events:
    print(json.dumps(ev), flush=True)
"#;
        let bin = write_fake_opencode(&dir, script);
        let def = test_def(&bin);
        let mcp = vec![McpServerSpec {
            name: "swarm".into(),
            command: vec!["swarmy".into(), "mcp-shim".into()],
            env: vec![("SWARM_PROJECT".into(), "demo".into())],
        }];
        let opts = AgentOptions::default().read_only();
        let drv = OpenCodeDriver::spawn_with(&def, &dir, mcp, opts, None).await.unwrap();
        assert_eq!(drv.discovered_models(), vec!["github-copilot/claude-sonnet-5.5", "github-copilot/gpt-6-astra"]);

        let sid = drv.new_session().await.unwrap();
        assert!(sid.starts_with("ses_swarmy_"));

        let mut rx = drv.events();
        drv.prompt("hello world".into()).await.unwrap();

        let mut saw_thought = false;
        let mut saw_text = false;
        let mut saw_tool = false;
        let mut saw_edit = false;
        let mut saw_usage = false;
        let mut saw_done = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AgentEvent::Thought(t) if t == "checking repo" => saw_thought = true,
                AgentEvent::Text(t) if t == "Echo: hello world" => saw_text = true,
                AgentEvent::ToolCall { title, status } if title == "edit: src/lib.rs" && status == "completed" => {
                    saw_tool = true
                }
                AgentEvent::FileEdit { path, added, removed }
                    if path == Path::new("src/lib.rs") && added == 1 && removed == 0 =>
                {
                    saw_edit = true
                }
                AgentEvent::Usage { total_tokens: 635, cached_tokens: 500, output_tokens: 25, .. } => saw_usage = true,
                AgentEvent::TurnEnded { stop_reason: TransportStop::Completed(r) } if r == "stop" => saw_done = true,
                _ => {}
            }
        }
        assert!(saw_thought && saw_text && saw_tool && saw_edit && saw_usage && saw_done);
        drv.shutdown().await;
        assert!(drv.has_exited());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn opencode_contract_error_and_cancel() {
        let dir = make_temp_dir("err");
        let script = r#"#!/usr/bin/env python3
import sys, json
if len(sys.argv) > 1 and sys.argv[1] == "models":
    sys.exit(0)
_ = sys.stdin.read()
print(json.dumps({"type": "error", "error": {"message": "model not supported"}}), flush=True)
sys.exit(1)
"#;
        let bin = write_fake_opencode(&dir, script);
        let def = test_def(&bin);
        let drv = OpenCodeDriver::spawn_with(&def, &dir, vec![], AgentOptions::default(), None).await.unwrap();
        let mut rx = drv.events();
        drv.prompt("boom".into()).await.unwrap();

        let mut saw_err = false;
        let mut saw_failed = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AgentEvent::Error(e) if e.contains("model not supported") => saw_err = true,
                AgentEvent::TurnEnded { stop_reason: TransportStop::Failed } => saw_failed = true,
                _ => {}
            }
        }
        assert!(saw_err && saw_failed);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
