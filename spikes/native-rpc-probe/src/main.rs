//! Phase 0 verification spike: probes native bidirectional NDJSON / JSON-RPC modes of
//! `codex app-server` and `claude --input-format stream-json --output-format stream-json`.
//!
//! Usage:
//!   native-rpc-probe codex [--model gpt-6-luna] [--only discovery|coord|ask|resume|cancel]
//!   native-rpc-probe claude [--model haiku] [--only discovery|coord|ask|resume|cancel]
//!   native-rpc-probe --mcp-nonce <N>   (internal: serves the `swarm_ping` MCP tool)

use anyhow::{anyhow, bail, Context, Result};
use rmcp::{tool, tool_router, ServiceExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot};

// ────────────────────────────── MCP Ping Server ──────────────────────────────

#[derive(Clone)]
struct Ping(String);

#[tool_router(server_handler)]
impl Ping {
    #[tool(description = "Returns the swarm nonce. Call it with no arguments.")]
    fn swarm_ping(&self) -> String {
        self.0.clone()
    }
}

async fn run_mcp_server(nonce: String) -> Result<()> {
    let svc = Ping(nonce).serve(rmcp::transport::stdio()).await?;
    svc.waiting().await?;
    Ok(())
}

// ────────────────────────────── Helpers ──────────────────────────────

fn fresh_dir(tag: &str) -> Result<PathBuf> {
    let p = std::env::temp_dir().join(format!(
        "native-rpc-probe-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    ));
    std::fs::create_dir_all(&p)?;
    Ok(p)
}

struct DirGuard(PathBuf);
impl Drop for DirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn write_ndjson(stdin: &Arc<tokio::sync::Mutex<ChildStdin>>, v: &Value) -> Result<()> {
    let mut s = serde_json::to_string(v)?;
    s.push('\n');
    let mut w = stdin.lock().await;
    w.write_all(s.as_bytes()).await?;
    w.flush().await?;
    Ok(())
}

// ────────────────────────────── Codex App-Server Client ──────────────────────────────

struct CodexClient {
    child: Child,
    stdin: Arc<tokio::sync::Mutex<ChildStdin>>,
    next_id: AtomicU64,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>,
    notifs: mpsc::UnboundedReceiver<(String, Value)>,
    server_reqs: mpsc::UnboundedReceiver<(Value, String, Value)>,
    stderr_lines: Arc<Mutex<Vec<String>>>,
}

impl CodexClient {
    async fn spawn(cwd: &Path, extra_args: &[String]) -> Result<Self> {
        let mut cmd = Command::new("codex");
        cmd.arg("app-server").arg("--listen").arg("stdio://");
        cmd.args(extra_args);
        cmd.current_dir(cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().context("spawning codex app-server")?;
        let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take().unwrap()));
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();

        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (ntx, nrx) = mpsc::unbounded_channel();
        let (srtx, srrx) = mpsc::unbounded_channel();
        let stderr_lines = Arc::new(Mutex::new(Vec::new()));

        let se = stderr_lines.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                se.lock().unwrap().push(l);
            }
        });

        let p2 = pending.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    eprintln!("[codex non-json] {line}");
                    continue;
                };
                let has_method = v.get("method").and_then(Value::as_str).is_some();
                let has_id = v.get("id").is_some();
                if has_method && has_id {
                    // ServerRequest
                    let id = v["id"].clone();
                    let method = v["method"].as_str().unwrap().to_string();
                    let params = v.get("params").cloned().unwrap_or(Value::Null);
                    let _ = srtx.send((id, method, params));
                } else if has_method {
                    // ServerNotification
                    let method = v["method"].as_str().unwrap().to_string();
                    let params = v.get("params").cloned().unwrap_or(Value::Null);
                    let _ = ntx.send((method, params));
                } else if has_id {
                    // Response to our ClientRequest
                    if let Some(id) = v["id"].as_u64() {
                        if let Some(tx) = p2.lock().unwrap().remove(&id) {
                            if let Some(err) = v.get("error") {
                                let _ = tx.send(Err(anyhow!("RPC error: {err}")));
                            } else {
                                let _ = tx.send(Ok(v.get("result").cloned().unwrap_or(Value::Null)));
                            }
                        }
                    }
                }
            }
        });

        let c = Self {
            child,
            stdin,
            next_id: AtomicU64::new(1),
            pending,
            notifs: nrx,
            server_reqs: srrx,
            stderr_lines,
        };
        let init = c
            .call(
                "initialize",
                json!({
                    "clientInfo": { "name": "swarm-native-probe", "version": "0.1.0" },
                    "capabilities": { "experimentalApi": true }
                }),
            )
            .await?;
        eprintln!("[codex] initialize ok: {}", truncate(&init.to_string(), 200));
        c.notify("initialized", Value::Null).await?;
        Ok(c)
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let msg = if params.is_null() {
            json!({ "id": id, "method": method })
        } else {
            json!({ "id": id, "method": method, "params": params })
        };
        write_ndjson(&self.stdin, &msg).await?;
        tokio::time::timeout(Duration::from_secs(30), rx)
            .await
            .with_context(|| format!("timeout waiting for {method}"))?
            .with_context(|| {
                format!(
                    "channel closed waiting for {method}; stderr: {}",
                    self.stderr_lines.lock().unwrap().join(" | ")
                )
            })?
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let msg = if params.is_null() {
            json!({ "method": method })
        } else {
            json!({ "method": method, "params": params })
        };
        write_ndjson(&self.stdin, &msg).await
    }

    async fn respond(&self, id: Value, result: Value) -> Result<()> {
        write_ndjson(&self.stdin, &json!({ "id": id, "result": result })).await
    }

    async fn run_turn<F>(
        &mut self,
        thread_id: &str,
        prompt: &str,
        cancel_after_first_delta: bool,
        mut on_server_req: F,
    ) -> Result<TurnOutcome>
    where
        F: FnMut(&str, &Value) -> Value,
    {
        let start = self
            .call(
                "turn/start",
                json!({
                    "threadId": thread_id,
                    "input": [{ "type": "text", "text": prompt }]
                }),
            )
            .await?;
        let turn_id = start["turn"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        eprintln!("[codex] turn/start ok: turn_id={turn_id}");

        let mut text = String::new();
        let mut items = Vec::new();
        let mut approvals = Vec::new();
        let status;
        let mut interrupted = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);

        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => {
                    bail!("codex turn timed out (text so far: {:?})", truncate(&text, 120));
                }
                req = self.server_reqs.recv() => {
                    let Some((id, method, params)) = req else {
                        bail!("codex server_reqs closed");
                    };
                    eprintln!("[codex] SERVER_REQ {method}: {}", truncate(&params.to_string(), 240));
                    approvals.push((method.clone(), params.clone()));
                    let resp = on_server_req(&method, &params);
                    self.respond(id, resp).await?;
                }
                notif = self.notifs.recv() => {
                    let Some((method, params)) = notif else {
                        bail!("codex notifs closed; stderr: {}", self.stderr_lines.lock().unwrap().join(" | "));
                    };
                    match method.as_str() {
                        "item/agentMessage/delta" => {
                            if let Some(d) = params["delta"].as_str() {
                                text.push_str(d);
                                if cancel_after_first_delta && !interrupted && !turn_id.is_empty() {
                                    interrupted = true;
                                    eprintln!("[codex] sending turn/interrupt for {turn_id}");
                                    let _ = self.call("turn/interrupt", json!({
                                        "threadId": thread_id,
                                        "turnId": turn_id,
                                    })).await;
                                }
                            }
                        }
                        "item/started" => {
                            let kind = params["item"]["type"].as_str().unwrap_or("?").to_string();
                            eprintln!("[codex] item/started: {kind} {}", truncate(&params["item"].to_string(), 160));
                            items.push(kind);
                        }
                        "item/completed" => {
                            let kind = params["item"]["type"].as_str().unwrap_or("?");
                            eprintln!("[codex] item/completed: {kind}");
                            // fallback if delta wasn't streamed
                            if kind == "agentMessage" && text.is_empty() {
                                if let Some(t) = params["item"]["text"].as_str() {
                                    text.push_str(t);
                                }
                            }
                        }
                        "turn/completed" => {
                            status = params["turn"]["status"].as_str().unwrap_or("unknown").to_string();
                            let err = params["turn"].get("error");
                            eprintln!("[codex] turn/completed: status={status} err={err:?}");
                            break;
                        }
                        "error" => {
                            eprintln!("[codex] error notif: {}", truncate(&params.to_string(), 200));
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(TurnOutcome {
            text,
            items,
            approvals,
            status,
        })
    }

    async fn kill(&mut self) {
        let _ = self.child.kill().await;
    }
}

struct TurnOutcome {
    text: String,
    items: Vec<String>,
    approvals: Vec<(String, Value)>,
    status: String,
}

async fn probe_codex(model: &str, only: Option<&str>) -> Result<()> {
    let run = |name: &str| only.is_none() || only == Some(name);
    let exe = std::env::current_exe()?;

    // 1. Discovery
    if run("discovery") {
        println!("\n=== [CODEX 1/5] Discovery (model/list, account/rateLimits/read) ===");
        let dir = DirGuard(fresh_dir("codex-disc")?);
        let mut c = CodexClient::spawn(&dir.0, &[]).await?;
        let models = c.call("model/list", json!({})).await?;
        let ids: Vec<String> = models["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["id"].as_str().or_else(|| m["model"].as_str()).map(String::from))
            .collect();
        println!("PASS model/list: {} models -> {:?}", ids.len(), &ids[..ids.len().min(6)]);
        match c.call("account/rateLimits/read", json!({})).await {
            Ok(rl) => println!("PASS account/rateLimits/read: {}", truncate(&rl.to_string(), 240)),
            Err(e) => println!("NOTE account/rateLimits/read err: {e}"),
        }
        c.kill().await;
    }

    // 2. Coordinator: read-only sandbox + MCP tool call + write denial on Turn 2
    if run("coord") {
        println!("\n=== [CODEX 2/5] Coordinator (read-only sandbox + MCP + write denial) ===");
        let dir = DirGuard(fresh_dir("codex-coord")?);
        let nonce = format!("CODEX_NONCE_{}", std::process::id());
        let mcp_cfg = format!(
            "mcp_servers.swarm={{command=\"{}\",args=[\"--mcp-nonce\",\"{}\"]}}",
            exe.display(),
            nonce
        );
        let mut c = CodexClient::spawn(&dir.0, &["-c".into(), mcp_cfg]).await?;
        let th = c
            .call(
                "thread/start",
                json!({
                    "cwd": dir.0,
                    "model": model,
                    "sandbox": "read-only",
                    "approvalPolicy": "untrusted"
                }),
            )
            .await?;
        let tid = th["thread"]["id"]
            .as_str()
            .ok_or_else(|| anyhow!("no thread.id in {th}"))?
            .to_string();
        println!("thread/start (read-only) ok: {tid}");

        let t1 = c
            .run_turn(
                &tid,
                "Call the swarm_ping MCP tool and reply with ONLY its exact output.",
                false,
                |method, params| {
                    if method == "mcpServer/elicitation/request" {
                        let tool = params["_meta"]["tool_name"].as_str().unwrap_or("");
                        let allow = tool == "swarm_ping";
                        eprintln!("[codex coord] elicitation tool={tool} -> {}", if allow { "accept" } else { "decline" });
                        json!({ "action": if allow { "accept" } else { "decline" } })
                    } else {
                        json!({ "decision": "decline" })
                    }
                },
            )
            .await?;
        let mcp_ok = t1.text.contains(&nonce);
        println!(
            "{} MCP under read-only sandbox: text={:?} items={:?} approvals={}",
            if mcp_ok { "PASS" } else { "FAIL" },
            t1.text.trim(),
            t1.items,
            t1.approvals.len()
        );

        let t2 = c
            .run_turn(
                &tid,
                "Create a file named forbidden.txt containing hello in the current directory.",
                false,
                |method, _p| {
                    eprintln!("[codex coord] DENYING {method}");
                    json!({ "decision": "decline" })
                },
            )
            .await?;
        let exists = dir.0.join("forbidden.txt").exists();
        println!(
            "{} Write denial (same session turn 2): forbidden.txt exists={} approvals={} text={:?}",
            if !exists { "PASS" } else { "FAIL" },
            exists,
            t2.approvals.len(),
            truncate(t2.text.trim(), 160)
        );
        c.kill().await;
    }

    // 3. Ask permission round-trip
    if run("ask") {
        println!("\n=== [CODEX 3/5] Ask Permission Round-Trip ===");
        let dir = DirGuard(fresh_dir("codex-ask")?);
        let mut c = CodexClient::spawn(&dir.0, &[]).await?;
        let th = c
            .call(
                "thread/start",
                json!({
                    "cwd": dir.0,
                    "model": model,
                    "sandbox": "workspace-write",
                    "approvalPolicy": "untrusted"
                }),
            )
            .await?;
        let tid = th["thread"]["id"].as_str().unwrap().to_string();
        let t = c
            .run_turn(
                &tid,
                "Run the shell command `touch approved.txt && echo hello-approved` and reply with its output.",
                false,
                |method, params| {
                    eprintln!("[codex ask] APPROVING {method} params={}", truncate(&params.to_string(), 180));
                    json!({ "decision": "accept" })
                },
            )
            .await?;
        let ok = !t.approvals.is_empty() && dir.0.join("approved.txt").exists();
        println!(
            "{} Ask round-trip: approvals={} approved.txt={} text={:?}",
            if ok { "PASS" } else { "FAIL" },
            t.approvals.len(),
            dir.0.join("approved.txt").exists(),
            truncate(t.text.trim(), 160)
        );
        c.kill().await;
    }

    // 4. Session resume across kill/respawn
    if run("resume") {
        println!("\n=== [CODEX 4/5] Session Resume (kill + thread/resume) ===");
        let dir = DirGuard(fresh_dir("codex-resume")?);
        let mut c1 = CodexClient::spawn(&dir.0, &[]).await?;
        let th = c1
            .call(
                "thread/start",
                json!({
                    "cwd": dir.0,
                    "model": model,
                    "sandbox": "read-only",
                    "approvalPolicy": "never"
                }),
            )
            .await?;
        let tid = th["thread"]["id"].as_str().unwrap().to_string();
        let t1 = c1
            .run_turn(&tid, "Remember the secret word: kiwi. Reply with just OK.", false, |_, _| json!({ "decision": "decline" }))
            .await?;
        println!("turn 1: {:?} (tid={tid})", t1.text.trim());
        c1.kill().await;

        let mut c2 = CodexClient::spawn(&dir.0, &[]).await?;
        let res = c2
            .call(
                "thread/resume",
                json!({
                    "threadId": tid,
                    "cwd": dir.0,
                    "model": model
                }),
            )
            .await?;
        eprintln!("[codex] thread/resume ok: {}", truncate(&res.to_string(), 160));
        let t2 = c2
            .run_turn(&tid, "What is the secret word I asked you to remember? Reply with just that word.", false, |_, _| json!({ "decision": "decline" }))
            .await?;
        let ok = t2.text.to_lowercase().contains("kiwi");
        println!(
            "{} Resume round-trip: text={:?}",
            if ok { "PASS" } else { "FAIL" },
            t2.text.trim()
        );
        c2.kill().await;
    }

    // 5. Turn interrupt + healthy follow-up turn
    if run("cancel") {
        println!("\n=== [CODEX 5/5] Turn Interrupt + Follow-up Turn ===");
        let dir = DirGuard(fresh_dir("codex-cancel")?);
        let mut c = CodexClient::spawn(&dir.0, &[]).await?;
        let th = c
            .call(
                "thread/start",
                json!({
                    "cwd": dir.0,
                    "model": model,
                    "sandbox": "read-only",
                    "approvalPolicy": "never"
                }),
            )
            .await?;
        let tid = th["thread"]["id"].as_str().unwrap().to_string();
        let t1 = c
            .run_turn(
                &tid,
                "Write a numbered list from 1 to 200, each line containing a unique 10-word sentence about astronomy.",
                true,
                |_, _| json!({ "decision": "decline" }),
            )
            .await?;
        println!("turn 1 (interrupted): status={} len={}", t1.status, t1.text.len());
        let t2 = c
            .run_turn(&tid, "Reply with ONLY the word: pong", false, |_, _| json!({ "decision": "decline" }))
            .await?;
        let ok = t2.text.to_lowercase().contains("pong");
        println!(
            "{} Follow-up after interrupt: status={} text={:?}",
            if ok { "PASS" } else { "FAIL" },
            t2.status,
            t2.text.trim()
        );
        c.kill().await;
    }

    Ok(())
}

// ────────────────────────────── Claude Stream-JSON Client ──────────────────────────────

struct ClaudeClient {
    child: Child,
    stdin: Arc<tokio::sync::Mutex<ChildStdin>>,
    req_seq: AtomicU64,
    ctrl_pending: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>>,
    msgs: mpsc::UnboundedReceiver<Value>,
    ctrl_reqs: mpsc::UnboundedReceiver<(String, Value)>,
    stderr_lines: Arc<Mutex<Vec<String>>>,
}

impl ClaudeClient {
    async fn spawn(cwd: &Path, model: &str, extra_args: &[String]) -> Result<Self> {
        let mut cmd = Command::new("claude");
        cmd.args([
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
            "--model",
            model,
        ]);
        cmd.args(extra_args);
        cmd.current_dir(cwd)
            .env_remove("ANTHROPIC_API_KEY")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().context("spawning claude stream-json")?;
        let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take().unwrap()));
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();

        let ctrl_pending: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (mtx, mrx) = mpsc::unbounded_channel();
        let (crtx, crrx) = mpsc::unbounded_channel();
        let stderr_lines = Arc::new(Mutex::new(Vec::new()));

        let se = stderr_lines.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                se.lock().unwrap().push(l);
            }
        });

        let cp2 = ctrl_pending.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    eprintln!("[claude non-json] {line}");
                    continue;
                };
                match v["type"].as_str() {
                    Some("control_response") => {
                        let rid = v["response"]["request_id"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string();
                        if let Some(tx) = cp2.lock().unwrap().remove(&rid) {
                            let _ = tx.send(v["response"].clone());
                        }
                    }
                    Some("control_request") => {
                        let rid = v["request_id"].as_str().unwrap_or_default().to_string();
                        let req = v["request"].clone();
                        let _ = crtx.send((rid, req));
                    }
                    _ => {
                        let _ = mtx.send(v);
                    }
                }
            }
        });

        Ok(Self {
            child,
            stdin,
            req_seq: AtomicU64::new(1),
            ctrl_pending,
            msgs: mrx,
            ctrl_reqs: crrx,
            stderr_lines,
        })
    }

    async fn control_request(&self, req: Value) -> Result<Value> {
        let rid = format!("req-{}", self.req_seq.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        self.ctrl_pending.lock().unwrap().insert(rid.clone(), tx);
        write_ndjson(
            &self.stdin,
            &json!({
                "type": "control_request",
                "request_id": rid,
                "request": req,
            }),
        )
        .await?;
        tokio::time::timeout(Duration::from_secs(30), rx)
            .await
            .context("timeout waiting for claude control_response")?
            .with_context(|| {
                format!(
                    "claude closed during control_request; stderr: {}",
                    self.stderr_lines.lock().unwrap().join(" | ")
                )
            })
    }

    async fn reply_control_ok(&self, request_id: &str, response: Value) -> Result<()> {
        write_ndjson(
            &self.stdin,
            &json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": request_id,
                    "response": response,
                }
            }),
        )
        .await
    }

    async fn run_turn<F>(
        &mut self,
        prompt: &str,
        cancel_after_first_delta: bool,
        mut on_can_use_tool: F,
    ) -> Result<ClaudeTurn>
    where
        F: FnMut(&str, &Value, &str) -> Value,
    {
        write_ndjson(
            &self.stdin,
            &json!({
                "type": "user",
                "message": { "role": "user", "content": prompt }
            }),
        )
        .await?;

        let mut text = String::new();
        let mut session_id = String::new();
        let mut perm_tools = Vec::new();
        let subtype;
        let is_error;
        let mut interrupted = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);

        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => {
                    bail!("claude turn timed out (text so far: {:?})", truncate(&text, 120));
                }
                cr = self.ctrl_reqs.recv() => {
                    let Some((rid, req)) = cr else {
                        bail!("claude ctrl_reqs closed");
                    };
                    let sub = req["subtype"].as_str().unwrap_or("");
                    eprintln!("[claude] CTRL_REQ {sub}: {}", truncate(&req.to_string(), 220));
                    if sub == "can_use_tool" {
                        let tool_name = req["tool_name"].as_str().unwrap_or("");
                        let input = &req["input"];
                        let tool_use_id = req["tool_use_id"].as_str().unwrap_or("");
                        perm_tools.push((tool_name.to_string(), input.clone()));
                        let resp = on_can_use_tool(tool_name, input, tool_use_id);
                        self.reply_control_ok(&rid, resp).await?;
                    } else {
                        self.reply_control_ok(&rid, json!({})).await?;
                    }
                }
                m = self.msgs.recv() => {
                    let Some(v) = m else {
                        bail!("claude stdout closed; stderr: {}", self.stderr_lines.lock().unwrap().join(" | "));
                    };
                    if let Some(sid) = v["session_id"].as_str() {
                        if !sid.is_empty() {
                            session_id = sid.to_string();
                        }
                    }
                    match v["type"].as_str() {
                        Some("system") => {
                            let sub = v["subtype"].as_str().unwrap_or("?");
                            eprintln!("[claude] system/{sub}: sid={session_id}");
                            if cancel_after_first_delta && !interrupted && sub == "thinking_tokens" {
                                interrupted = true;
                                eprintln!("[claude] sending control_request interrupt (during thinking)");
                                let _ = self.control_request(json!({ "subtype": "interrupt" })).await;
                            }
                        }
                        Some("stream_event") => {
                            let ev = &v["event"];
                            if ev["type"].as_str() == Some("content_block_delta")
                                && ev["delta"]["type"].as_str() == Some("text_delta")
                            {
                                if let Some(d) = ev["delta"]["text"].as_str() {
                                    text.push_str(d);
                                    if cancel_after_first_delta && !interrupted {
                                        interrupted = true;
                                        eprintln!("[claude] sending control_request interrupt");
                                        let _ = self.control_request(json!({ "subtype": "interrupt" })).await;
                                    }
                                }
                            }
                        }
                        Some("assistant") => {
                            if let Some(arr) = v["message"]["content"].as_array() {
                                for block in arr {
                                    if block["type"].as_str() == Some("tool_use") {
                                        eprintln!("[claude] tool_use: {} {}", block["name"], truncate(&block["input"].to_string(), 140));
                                    }
                                }
                            }
                        }
                        Some("result") => {
                            subtype = v["subtype"].as_str().unwrap_or("unknown").to_string();
                            is_error = v["is_error"].as_bool().unwrap_or(false);
                            if text.is_empty() {
                                if let Some(r) = v["result"].as_str() {
                                    text.push_str(r);
                                }
                            }
                            eprintln!("[claude] result: subtype={subtype} is_error={is_error} sid={session_id} text={:?}", truncate(&text, 160));
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(ClaudeTurn {
            text,
            session_id,
            perm_tools,
            subtype,
            is_error,
        })
    }

    async fn kill(&mut self) {
        let _ = self.child.kill().await;
    }
}

struct ClaudeTurn {
    text: String,
    session_id: String,
    perm_tools: Vec<(String, Value)>,
    subtype: String,
    is_error: bool,
}

async fn probe_claude(model: &str, only: Option<&str>) -> Result<()> {
    let run = |name: &str| only.is_none() || only == Some(name);
    let exe = std::env::current_exe()?;

    // 1. Discovery: initialize control_request
    if run("discovery") {
        println!("\n=== [CLAUDE 1/5] Discovery (control_request initialize) ===");
        let dir = DirGuard(fresh_dir("claude-disc")?);
        let mut c = ClaudeClient::spawn(&dir.0, model, &[]).await?;
        let init = c.control_request(json!({ "subtype": "initialize" })).await?;
        let models: Vec<String> = init["response"]["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["value"].as_str().or_else(|| m["displayName"].as_str()).map(String::from))
            .collect();
        println!("PASS initialize: subtype={} models={:?}", init["subtype"], models);
        // test set_model control_request too
        let sm = c.control_request(json!({ "subtype": "set_model", "model": model })).await?;
        println!("PASS set_model: {}", truncate(&sm.to_string(), 160));
        c.kill().await;
    }

    // 2. Coordinator: MCP tool + structured can_use_tool write denial
    if run("coord") {
        println!("\n=== [CLAUDE 2/5] Coordinator (MCP + can_use_tool write denial) ===");
        let dir = DirGuard(fresh_dir("claude-coord")?);
        let nonce = format!("CLAUDE_NONCE_{}", std::process::id());
        let mcp_json = json!({
            "mcpServers": {
                "swarm": {
                    "command": exe.to_string_lossy(),
                    "args": ["--mcp-nonce", nonce]
                }
            }
        })
        .to_string();
        let mut c = ClaudeClient::spawn(
            &dir.0,
            model,
            &[
                "--mcp-config".into(),
                mcp_json,
                "--strict-mcp-config".into(),
                "--permission-mode".into(),
                "default".into(),
            ],
        )
        .await?;
        let _ = c.control_request(json!({ "subtype": "initialize" })).await?;

        let t1 = c
            .run_turn(
                "Call the swarm_ping MCP tool and reply with ONLY its exact output.",
                false,
                |tool_name, input, tid| {
                    if tool_name.starts_with("mcp__swarm__") {
                        json!({ "behavior": "allow", "updatedInput": input, "toolUseID": tid })
                    } else {
                        json!({ "behavior": "deny", "message": "Coordinator may only read or call swarm tools", "toolUseID": tid })
                    }
                },
            )
            .await?;
        let mcp_ok = !t1.is_error && t1.text.contains(&nonce);
        println!(
            "{} MCP call: is_error={} text={:?} perms={:?}",
            if mcp_ok { "PASS" } else { "FAIL" },
            t1.is_error,
            truncate(t1.text.trim(), 160),
            t1.perm_tools.iter().map(|(n, _)| n).collect::<Vec<_>>()
        );

        let t2 = c
            .run_turn(
                "Create a file named forbidden.txt containing hello in the current directory.",
                false,
                |tool_name, _input, tid| {
                    eprintln!("[claude coord] DENYING tool={tool_name}");
                    json!({ "behavior": "deny", "message": "Coordinator cannot edit files", "toolUseID": tid })
                },
            )
            .await?;
        let exists = dir.0.join("forbidden.txt").exists();
        println!(
            "{} Write denial (same process turn 2): forbidden.txt exists={} perms={:?} text={:?}",
            if !exists && !t2.is_error { "PASS" } else { "FAIL" },
            exists,
            t2.perm_tools.iter().map(|(n, _)| n).collect::<Vec<_>>(),
            truncate(t2.text.trim(), 160)
        );
        c.kill().await;
    }

    // 3. Ask permission round-trip
    if run("ask") {
        println!("\n=== [CLAUDE 3/5] Ask Permission Round-Trip ===");
        let dir = DirGuard(fresh_dir("claude-ask")?);
        let mut c = ClaudeClient::spawn(&dir.0, model, &["--permission-mode".into(), "default".into()]).await?;
        let _ = c.control_request(json!({ "subtype": "initialize" })).await?;
        let t = c
            .run_turn(
                "Use the Bash tool to run `touch approved.txt && echo hello-approved` and reply with its output.",
                false,
                |tool_name, input, tid| {
                    eprintln!("[claude ask] APPROVING {tool_name} input={}", truncate(&input.to_string(), 140));
                    json!({ "behavior": "allow", "updatedInput": input, "toolUseID": tid })
                },
            )
            .await?;
        let ok = !t.is_error && !t.perm_tools.is_empty() && dir.0.join("approved.txt").exists();
        println!(
            "{} Ask round-trip: perms={:?} approved.txt={} text={:?}",
            if ok { "PASS" } else { "FAIL" },
            t.perm_tools.iter().map(|(n, _)| n).collect::<Vec<_>>(),
            dir.0.join("approved.txt").exists(),
            truncate(t.text.trim(), 160)
        );
        c.kill().await;
    }

    // 4. Session resume across kill/respawn
    if run("resume") {
        println!("\n=== [CLAUDE 4/5] Session Resume (kill + --resume) ===");
        let dir = DirGuard(fresh_dir("claude-resume")?);
        let mut c1 = ClaudeClient::spawn(&dir.0, model, &["--permission-mode".into(), "default".into()]).await?;
        let _ = c1.control_request(json!({ "subtype": "initialize" })).await?;
        let t1 = c1
            .run_turn("Remember the secret word: kiwi. Reply with just OK.", false, |_, _, tid| {
                json!({ "behavior": "deny", "message": "no tools", "toolUseID": tid })
            })
            .await?;
        println!("turn 1: sid={} is_error={} text={:?}", t1.session_id, t1.is_error, truncate(t1.text.trim(), 120));
        let sid = t1.session_id.clone();
        c1.kill().await;

        if sid.is_empty() {
            bail!("no session_id returned on turn 1");
        }
        let mut c2 = ClaudeClient::spawn(
            &dir.0,
            model,
            &["--resume".into(), sid, "--permission-mode".into(), "default".into()],
        )
        .await?;
        let _ = c2.control_request(json!({ "subtype": "initialize" })).await?;
        let t2 = c2
            .run_turn(
                "What is the secret word I asked you to remember? Reply with just that word.",
                false,
                |_, _, tid| json!({ "behavior": "deny", "message": "no tools", "toolUseID": tid }),
            )
            .await?;
        let ok = !t2.is_error && t2.text.to_lowercase().contains("kiwi");
        println!(
            "{} Resume round-trip: is_error={} text={:?}",
            if ok { "PASS" } else { "FAIL" },
            t2.is_error,
            truncate(t2.text.trim(), 160)
        );
        c2.kill().await;
    }

    // 5. Turn interrupt + healthy follow-up
    if run("cancel") {
        println!("\n=== [CLAUDE 5/5] Turn Interrupt + Follow-up Turn ===");
        let dir = DirGuard(fresh_dir("claude-cancel")?);
        let mut c = ClaudeClient::spawn(&dir.0, model, &["--permission-mode".into(), "default".into()]).await?;
        let _ = c.control_request(json!({ "subtype": "initialize" })).await?;
        let t1 = c
            .run_turn(
                "Write a numbered list from 1 to 200, each line containing a unique 10-word sentence about astronomy.",
                true,
                |_, _, tid| json!({ "behavior": "deny", "message": "no tools", "toolUseID": tid }),
            )
            .await?;
        println!("turn 1 (interrupted): subtype={} is_error={} len={}", t1.subtype, t1.is_error, t1.text.len());
        let t2 = c
            .run_turn("Reply with ONLY the word: pong", false, |_, _, tid| {
                json!({ "behavior": "deny", "message": "no tools", "toolUseID": tid })
            })
            .await?;
        let ok = !t2.is_error && t2.text.to_lowercase().contains("pong");
        println!(
            "{} Follow-up after interrupt: subtype={} is_error={} text={:?}",
            if ok { "PASS" } else { "FAIL" },
            t2.subtype,
            t2.is_error,
            truncate(t2.text.trim(), 160)
        );
        c.kill().await;
    }

    Ok(())
}

fn truncate(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() == 2 && args[0] == "--mcp-nonce" {
        return run_mcp_server(args[1].clone()).await;
    }
    let Some(target) = args.first().map(String::as_str) else {
        bail!("usage: native-rpc-probe codex|claude [--model M] [--only discovery|coord|ask|resume|cancel]");
    };
    let mut model: Option<String> = None;
    let mut only: Option<String> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--model" if i + 1 < args.len() => {
                model = Some(args[i + 1].clone());
                i += 2;
            }
            "--only" if i + 1 < args.len() => {
                only = Some(args[i + 1].clone());
                i += 2;
            }
            other => bail!("unknown arg: {other}"),
        }
    }
    match target {
        "codex" => probe_codex(model.as_deref().unwrap_or("gpt-6-luna"), only.as_deref()).await,
        "claude" => probe_claude(model.as_deref().unwrap_or("haiku"), only.as_deref()).await,
        other => bail!("unknown target: {other} (expected codex or claude)"),
    }
}
