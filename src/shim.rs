//! `swarm mcp-shim --project <id> [--thread <tid>]`: a stdio MCP server spawned by a
//! coordinator or worker thread. Every tool call is relayed to the daemon over its Unix
//! socket as `Request::Tool` and the daemon's JSON answer is returned.
//!
//! Coordinators receive all 9 orchestration tools (`Shim`), including `diff_thread`.
//! Worker threads receive peer & check-in tools (`ThreadShim`: `list_threads`, `read_thread`,
//! `message_thread`, `ask_coordinator`) so threads can inspect/talk to peers and check in with
//! the coordinator when genuinely blocked.
use crate::ipc::Request;
use anyhow::{bail, Context, Result};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router, ServiceExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Clone)]
struct Shim {
    project: i64,
    from_thread: Option<i64>,
    socket: PathBuf,
}

#[derive(Clone)]
struct ThreadShim(Shim);

#[derive(Serialize, Deserialize, JsonSchema)]
struct StartThread {
    /// 2-5 words naming the subject, e.g. "Count README words"
    title: String,
    /// agent id: claude, codex, copilot, agy or opencode (see your instructions)
    harness: String,
    /// complete, self-contained instructions for the thread
    task: String,
    /// optional model id for that agent; omit to use its default
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    /// optional reasoning/thinking effort (low, medium, high, xhigh, max); omit to use provider default
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    /// true for threads that only read and report (research, questions): they work in the
    /// project folder itself. Omit for anything that may change files: those get their own
    /// copy, and the user applies the changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    readonly: Option<bool>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct MessageThread {
    /// the thread number (#N)
    thread_id: i64,
    /// what to tell or ask the thread
    text: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct ReadThreadRef {
    /// the thread number (#N) for your own threads, or "@owner#N" for a teammate's read-only thread in a shared project
    thread_id: Value,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct ThreadRef {
    /// the thread number (#N)
    thread_id: i64,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct Memory {
    /// the full new project memory (replaces the old one); a few short lines
    text: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct Rename {
    /// a short human name, 2-4 words
    name: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct NeedsYou {
    /// the thread number (#N)
    thread_id: i64,
    /// the question the user has to answer
    question: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct AskCoordinator {
    /// concise question, ambiguity, or tradeoff needing confirmation from the coordinator
    question: String,
}

impl Shim {
    async fn call(&self, name: &str, args: Value) -> Result<String, String> {
        self.relay(name, args).await.map_err(|e| format!("{e:#}"))
    }

    async fn relay(&self, name: &str, args: Value) -> Result<String> {
        let req = Request::Tool {
            project: self.project,
            from_thread: self.from_thread,
            name: name.to_string(),
            args,
        };
        let mut s = tokio::net::UnixStream::connect(&self.socket)
            .await
            .with_context(|| format!("connecting to swarm at {}", self.socket.display()))?;
        let mut line = serde_json::to_string(&req)?;
        line.push('\n');
        s.write_all(line.as_bytes()).await?;
        let mut reply = String::new();
        BufReader::new(s).read_line(&mut reply).await?;
        let v: Value = serde_json::from_str(&reply).context("bad reply from swarm")?;
        if let Some(e) = v.get("error") {
            bail!("{}", e.as_str().unwrap_or("swarm error"));
        }
        Ok(v.get("tool_result").cloned().unwrap_or(Value::Null).to_string())
    }
}

fn to_value<T: Serialize>(t: &T) -> Value {
    serde_json::to_value(t).unwrap_or(Value::Null)
}

#[tool_router(server_handler)]
impl Shim {
    #[tool(description = "Start a new thread (a background AI agent) on a new subject. Returns {thread_id}. \
                          Its report comes back to you as a message when it finishes; do not wait or poll.")]
    async fn start_thread(&self, Parameters(a): Parameters<StartThread>) -> Result<String, String> {
        self.call("start_thread", to_value(&a)).await
    }

    #[tool(description = "Send more work or a question to an existing thread. Returns {queued}: true when \
                          it waits behind the thread's current work.")]
    async fn message_thread(&self, Parameters(a): Parameters<MessageThread>) -> Result<String, String> {
        self.call("message_thread", to_value(&a)).await
    }

    #[tool(
        description = "List this project's threads: [{id, title, harness, status}].",
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    async fn list_threads(&self) -> Result<String, String> {
        self.call("list_threads", Value::Object(Default::default())).await
    }

    #[tool(
        description = "A thread's status, changed files, and last report (pass integer N for your thread, or \"@owner#N\" for a teammate's read-only thread).",
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    async fn read_thread(&self, Parameters(a): Parameters<ReadThreadRef>) -> Result<String, String> {
        self.call("read_thread", to_value(&a)).await
    }

    #[tool(
        description = "Inspect a thread's actual unified git diff and changed files (size-capped) to review its work before signing off or asking for fixes.",
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    async fn diff_thread(&self, Parameters(a): Parameters<ThreadRef>) -> Result<String, String> {
        self.call("diff_thread", to_value(&a)).await
    }

    #[tool(description = "Stop a thread: cancels its work and drops messages waiting for it.")]
    async fn stop_thread(&self, Parameters(a): Parameters<ThreadRef>) -> Result<String, String> {
        self.call("stop_thread", to_value(&a)).await
    }

    #[tool(description = "Replace the project memory with the given text (keep it short). It is part of your \
                          instructions in later sessions.")]
    async fn update_memory(&self, Parameters(a): Parameters<Memory>) -> Result<String, String> {
        self.call("update_memory", to_value(&a)).await
    }

    #[tool(description = "Rename the project (a short human name, 2-4 words).")]
    async fn rename_project(&self, Parameters(a): Parameters<Rename>) -> Result<String, String> {
        self.call("rename_project", to_value(&a)).await
    }

    #[tool(description = "Mark a thread as waiting for the user and post the question in the project chat.")]
    async fn mark_needs_you(&self, Parameters(a): Parameters<NeedsYou>) -> Result<String, String> {
        self.call("mark_needs_you", to_value(&a)).await
    }
}

#[tool_router(server_handler)]
impl ThreadShim {
    #[tool(
        description = "List all threads in this swarm project: [{id, title, harness, status}].",
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    async fn list_threads(&self) -> Result<String, String> {
        self.0.call("list_threads", Value::Object(Default::default())).await
    }

    #[tool(
        description = "Read another thread's status, changed files, and full last report (pass integer N for your own peer thread, or \"@owner#N\" for a teammate's read-only thread in a shared project).",
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    async fn read_thread(&self, Parameters(a): Parameters<ReadThreadRef>) -> Result<String, String> {
        self.0.call("read_thread", to_value(&a)).await
    }

    #[tool(
        description = "Send a question or message directly to another thread (#N) in this project. Returns {queued}. Use read_thread first if you only need its existing report.",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = false)
    )]
    async fn message_thread(&self, Parameters(a): Parameters<MessageThread>) -> Result<String, String> {
        self.0.call("message_thread", to_value(&a)).await
    }

    #[tool(
        description = "Ask the coordinator for clarification or confirmation when genuinely blocked on an ambiguity, risky architectural tradeoff, or cross-thread decision you cannot resolve from the codebase. Do not use for routine steps or trivial choices. After calling this, stop your turn and wait to be resumed with the answer.",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = false)
    )]
    async fn ask_coordinator(&self, Parameters(a): Parameters<AskCoordinator>) -> Result<String, String> {
        self.0.call("ask_coordinator", to_value(&a)).await
    }
}

pub fn run(project: i64, thread: Option<i64>, socket: Option<PathBuf>) -> Result<()> {
    let shim = Shim { project, from_thread: thread, socket: socket.unwrap_or_else(crate::paths::socket) };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async move {
        if thread.is_some() {
            let svc = ThreadShim(shim).serve(rmcp::transport::stdio()).await?;
            svc.waiting().await?;
        } else {
            let svc = shim.serve(rmcp::transport::stdio()).await?;
            svc.waiting().await?;
        }
        Ok(())
    })
}
