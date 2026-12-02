//! ACP probe: drives one harness over ACP, offering a tiny stdio MCP server
//! (`swarm_ping`) via `session/new.mcpServers`, and checks the agent calls it.
//!
//! Usage:
//!   acp-probe <cmd> [--arg A]... [--env K=V]... [--session-test]
//!   acp-probe --mcp-nonce N        (internal: serves the MCP tool)
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::*;
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Agent};
use anyhow::{anyhow, Result};
use rmcp::{tool, tool_router, ServiceExt};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone)]
struct Ping(String);

#[tool_router(server_handler)]
impl Ping {
    #[tool(description = "Returns the swarm nonce. Call it with no arguments.")]
    fn swarm_ping(&self) -> String {
        self.0.clone()
    }
}

#[derive(Default)]
struct Seen {
    text: String,
    tool_calls: Vec<String>,
}

async fn session(
    cmd: &str,
    args: &[String],
    envs: &[(String, String)],
    cwd: &std::path::Path,
    nonce: &str,
    mode: Mode,
    seen: Arc<Mutex<Seen>>,
) -> Result<Option<String>> {
    let mut cfg = AcpAgentConfig::new(cmd).args(args.iter().cloned());
    for (k, v) in envs {
        cfg = cfg.env(k, v);
    }
    let agent = AcpAgent::new(cfg);
    let exe = std::env::current_exe()?;
    let mcp = McpServer::Stdio(
        McpServerStdio::new("swarm", exe)
            .args(vec!["--mcp-nonce".into(), nonce.into()]),
    );
    let seen2 = seen.clone();
    let cwd = cwd.to_path_buf();
    let result: Result<Option<String>, agent_client_protocol::Error> = agent_client_protocol::Client
        .v1()
        .on_receive_notification(
            async move |n: SessionNotification, _cx| {
                let mut s = seen2.lock().unwrap();
                match &n.update {
                    SessionUpdate::AgentMessageChunk(c) => {
                        if let ContentBlock::Text(t) = &c.content {
                            s.text.push_str(&t.text);
                        }
                    }
                    SessionUpdate::ToolCall(tc) => {
                        s.tool_calls.push(format!("{:?}", tc.title));
                    }
                    SessionUpdate::ToolCallUpdate(u) => {
                        if let Some(t) = &u.fields.title {
                            s.tool_calls.push(format!("upd:{t:?}"));
                        }
                        if let Some(raw) = &u.fields.raw_input {
                            s.tool_calls.push(format!("in:{raw}"));
                        }
                    }
                    _ => {}
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |req: RequestPermissionRequest, responder, _c| {
                eprintln!("[probe] auto-approving permission: {:?}", req.tool_call.fields.title);
                let pick = [PermissionOptionKind::AllowOnce, PermissionOptionKind::AllowAlways]
                    .iter()
                    .find_map(|k| req.options.iter().find(|o| o.kind == *k).map(|o| o.option_id.clone()));
                match pick {
                    Some(id) => responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id)),
                    )),
                    None => responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Cancelled,
                    )),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(agent, |conn: ConnectionTo<Agent>| async move {
            let init = conn
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let caps = serde_json::to_string(&init.agent_capabilities).unwrap_or_default();
            eprintln!("[probe] agentInfo: {:?}", init.agent_info);
            eprintln!("[probe] agentCapabilities: {caps}");
            let prompt = |sid: SessionId, text: &str| {
                PromptRequest::new(sid, vec![ContentBlock::Text(TextContent::new(text.to_string()))])
            };
            let sid = match &mode {
                Mode::Ping | Mode::Remember => {
                    let mut req = NewSessionRequest::new(cwd.clone());
                    if matches!(mode, Mode::Ping) {
                        req.mcp_servers = vec![mcp];
                    }
                    let r = conn.send_request(req).block_task().await?;
                    eprintln!(
                        "[probe] session/new ok: {} modes={:?} configOptions={}",
                        r.session_id.0,
                        r.modes.as_ref().map(|m| m.available_modes.iter().map(|x| x.id.0.to_string()).collect::<Vec<_>>()),
                        serde_json::to_string(&r.config_options).unwrap_or_default()
                    );
                    r.session_id
                }
                Mode::Load(id) => {
                    let sid = SessionId::new(id.clone());
                    conn.send_request(LoadSessionRequest::new(sid.clone(), cwd.clone()))
                        .block_task()
                        .await?;
                    eprintln!("[probe] session/load ok");
                    seen.lock().unwrap().text.clear(); // drop replayed history
                    sid
                }
            };
            let text = match &mode {
                Mode::Ping => "Call the swarm_ping tool and reply with exactly its output.",
                Mode::Remember => "Remember the word kiwi. Reply with just: ok",
                Mode::Load(_) => "What word did I ask you to remember? Reply with just the word.",
            };
            let resp = conn.send_request(prompt(sid.clone(), text)).block_task().await?;
            eprintln!("[probe] stop reason: {:?}", resp.stop_reason);
            Ok(Some(sid.0.to_string()))
        })
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    result.map_err(|e| anyhow!("{e:?}"))
}

#[derive(Clone)]
enum Mode {
    Ping,
    Remember,
    Load(String),
}

#[tokio::main]
async fn main() -> Result<()> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(|s| s.as_str()) == Some("--mcp-nonce") {
        let svc = Ping(argv.get(1).cloned().unwrap_or_default())
            .serve(rmcp::transport::stdio())
            .await?;
        svc.waiting().await?;
        return Ok(());
    }
    let cmd = argv.first().ok_or_else(|| anyhow!("usage: acp-probe <cmd> [--arg A].. [--env K=V].. [--session-test]"))?.clone();
    let mut args = vec![];
    let mut envs = vec![];
    let mut session_test = false;
    let mut files: Vec<(String, String)> = vec![];
    let mut i = 1;
    while i < argv.len() {
        match argv[i].as_str() {
            "--arg" => { args.push(argv[i + 1].clone()); i += 2; }
            "--env" => {
                let (k, v) = argv[i + 1].split_once('=').ok_or_else(|| anyhow!("bad --env"))?;
                envs.push((k.to_string(), v.to_string()));
                i += 2;
            }
            "--file" => {
                let (k, v) = argv[i + 1].split_once('=').ok_or_else(|| anyhow!("bad --file"))?;
                files.push((k.to_string(), v.to_string()));
                i += 2;
            }
            "--session-test" => { session_test = true; i += 1; }
            o => return Err(anyhow!("unknown option {o}")),
        }
    }
    let dir = std::env::temp_dir().join(format!("acp-probe-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    for (k, v) in &files {
        let p = dir.join(k);
        if let Some(d) = p.parent() { std::fs::create_dir_all(d)?; }
        std::fs::write(p, v)?; // seed per-project config in the temp cwd (never global config)
    }
    let nonce = format!("swarm-{:x}", std::process::id() as u64 * 2654435761 % 0xffffff);

    // Step A: mcp tool call
    let seen = Arc::new(Mutex::new(Seen::default()));
    let r = session(&cmd, &args, &envs, &dir, &nonce, Mode::Ping, seen.clone()).await;
    let s = seen.lock().unwrap();
    println!("tool_calls: {:?}", s.tool_calls);
    println!("final text: {:?}", s.text);
    match &r {
        Ok(_) => println!("MCP_TOOL_CALL: {}", if s.text.contains(&nonce) { "PASS" } else { "FAIL (nonce missing)" }),
        Err(e) => println!("MCP_TOOL_CALL: ERROR {e}"),
    }
    drop(s);

    if session_test {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let sid = session(&cmd, &args, &envs, &dir, &nonce, Mode::Remember, seen.clone()).await;
        match sid {
            Ok(Some(sid)) => {
                // agent process was killed when the connection closed; respawn + load
                let seen = Arc::new(Mutex::new(Seen::default()));
                let r = session(&cmd, &args, &envs, &dir, &nonce, Mode::Load(sid), seen.clone()).await;
                let t = seen.lock().unwrap().text.clone();
                println!("load reply: {t:?}");
                match r {
                    Ok(_) => println!("LOAD_SESSION: {}", if t.to_lowercase().contains("kiwi") { "PASS" } else { "FAIL (no kiwi)" }),
                    Err(e) => println!("LOAD_SESSION: ERROR {e}"),
                }
            }
            other => println!("LOAD_SESSION: ERROR first session {other:?}"),
        }
    }
    Ok(())
}
